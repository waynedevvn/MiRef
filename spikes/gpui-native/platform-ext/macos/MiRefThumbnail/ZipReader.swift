import Compression
import Foundation

/// Minimal ZIP central-directory reader that extracts a single named entry without loading the archive.
enum ZipReader {
    private static let maxEntryBytes: UInt64 = 16 * 1024 * 1024
    private static let maxCentralDirBytes: UInt64 = 32 * 1024 * 1024

    static func extractEntry(named target: String, from url: URL) -> Data? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        guard let fileSize = try? handle.seekToEnd(), fileSize >= 22 else { return nil }

        let tailLen = min(fileSize, 65_557)
        let tailOffset = fileSize - tailLen
        guard let tail = readBytes(handle, offset: tailOffset, length: Int(tailLen)) else { return nil }

        guard let eocdPos = findEOCD(in: tail) else { return nil }
        var cdSize = UInt64(readU32(tail, eocdPos + 12))
        var cdOffset = UInt64(readU32(tail, eocdPos + 16))

        if cdSize == 0xFFFF_FFFF || cdOffset == 0xFFFF_FFFF {
            guard let z64 = readZip64EOCD(handle: handle, tail: tail, tailOffset: tailOffset, eocdPos: eocdPos) else {
                return nil
            }
            cdSize = z64.cdSize
            cdOffset = z64.cdOffset
        }
        guard cdSize > 0, cdSize <= maxCentralDirBytes, cdOffset <= fileSize, cdSize <= fileSize - cdOffset else {
            return nil
        }
        guard let cd = readBytes(handle, offset: cdOffset, length: Int(cdSize)) else { return nil }

        guard let entry = findEntry(named: target, in: cd) else { return nil }
        guard entry.uncompressedSize > 0, entry.uncompressedSize <= maxEntryBytes else { return nil }
        guard entry.compressedSize <= maxEntryBytes else { return nil }
        guard entry.localHeaderOffset <= fileSize, fileSize - entry.localHeaderOffset >= 30 else { return nil }

        guard let lfh = readBytes(handle, offset: entry.localHeaderOffset, length: 30) else { return nil }
        guard readU32(lfh, 0) == 0x0403_4B50 else { return nil }
        let nameLen = UInt64(readU16(lfh, 26))
        let extraLen = UInt64(readU16(lfh, 28))
        let dataOffset = entry.localHeaderOffset + 30 + nameLen + extraLen
        guard dataOffset <= fileSize, entry.compressedSize <= fileSize - dataOffset else { return nil }

        guard let raw = readBytes(handle, offset: dataOffset, length: Int(entry.compressedSize)) else { return nil }
        switch entry.method {
        case 0:
            return raw.count == Int(entry.uncompressedSize) ? raw : nil
        case 8:
            return inflateRawDeflate(raw, expectedSize: Int(entry.uncompressedSize))
        default:
            return nil
        }
    }

    private struct CentralEntry {
        let method: UInt16
        let compressedSize: UInt64
        let uncompressedSize: UInt64
        let localHeaderOffset: UInt64
    }

    private static func findEOCD(in tail: Data) -> Int? {
        guard tail.count >= 22 else { return nil }
        var i = tail.count - 22
        while true {
            if readU32(tail, i) == 0x0605_4B50 {
                let commentLen = Int(readU16(tail, i + 20))
                if i + 22 + commentLen == tail.count {
                    return i
                }
            }
            if i == 0 { return nil }
            i -= 1
        }
    }

    private static func readZip64EOCD(
        handle: FileHandle, tail: Data, tailOffset: UInt64, eocdPos: Int
    ) -> (cdSize: UInt64, cdOffset: UInt64)? {
        guard eocdPos >= 20 else { return nil }
        let locPos = eocdPos - 20
        guard readU32(tail, locPos) == 0x0706_4B50 else { return nil }
        let z64Offset = readU64(tail, locPos + 8)
        guard z64Offset < tailOffset + UInt64(locPos) else { return nil }
        guard let z64 = readBytes(handle, offset: z64Offset, length: 56) else { return nil }
        guard readU32(z64, 0) == 0x0606_4B50 else { return nil }
        return (readU64(z64, 40), readU64(z64, 48))
    }

    private static func findEntry(named target: String, in cd: Data) -> CentralEntry? {
        let targetBytes = Data(target.utf8)
        var pos = 0
        while pos + 46 <= cd.count {
            guard readU32(cd, pos) == 0x0201_4B50 else { return nil }
            let method = readU16(cd, pos + 10)
            var compSize = UInt64(readU32(cd, pos + 20))
            var uncompSize = UInt64(readU32(cd, pos + 24))
            let nameLen = Int(readU16(cd, pos + 28))
            let extraLen = Int(readU16(cd, pos + 30))
            let commentLen = Int(readU16(cd, pos + 32))
            var localOffset = UInt64(readU32(cd, pos + 42))
            let nameStart = pos + 46
            let extraStart = nameStart + nameLen
            let next = extraStart + extraLen + commentLen
            guard next <= cd.count else { return nil }

            if nameLen == targetBytes.count, cd[nameStart..<extraStart] == targetBytes {
                if uncompSize == 0xFFFF_FFFF || compSize == 0xFFFF_FFFF || localOffset == 0xFFFF_FFFF {
                    parseZip64Extra(
                        cd[extraStart..<(extraStart + extraLen)],
                        uncompSize: &uncompSize,
                        compSize: &compSize,
                        localOffset: &localOffset
                    )
                }
                return CentralEntry(
                    method: method,
                    compressedSize: compSize,
                    uncompressedSize: uncompSize,
                    localHeaderOffset: localOffset
                )
            }
            pos = next
        }
        return nil
    }

    private static func parseZip64Extra(
        _ extra: Data, uncompSize: inout UInt64, compSize: inout UInt64, localOffset: inout UInt64
    ) {
        let base = extra.startIndex
        var i = 0
        while i + 4 <= extra.count {
            let headerID = readU16(extra, base + i)
            let size = Int(readU16(extra, base + i + 2))
            let fieldStart = base + i + 4
            guard i + 4 + size <= extra.count else { return }
            if headerID == 0x0001 {
                var p = fieldStart
                let end = fieldStart + size
                if uncompSize == 0xFFFF_FFFF, p + 8 <= end {
                    uncompSize = readU64(extra, p)
                    p += 8
                }
                if compSize == 0xFFFF_FFFF, p + 8 <= end {
                    compSize = readU64(extra, p)
                    p += 8
                }
                if localOffset == 0xFFFF_FFFF, p + 8 <= end {
                    localOffset = readU64(extra, p)
                }
                return
            }
            i += 4 + size
        }
    }

    private static func inflateRawDeflate(_ compressed: Data, expectedSize: Int) -> Data? {
        guard expectedSize > 0 else { return nil }
        var output = Data(count: expectedSize)
        let decoded = output.withUnsafeMutableBytes { dstBuf -> Int in
            compressed.withUnsafeBytes { srcBuf -> Int in
                guard let dstPtr = dstBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                      let srcPtr = srcBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                else { return 0 }
                return compression_decode_buffer(
                    dstPtr, expectedSize,
                    srcPtr, compressed.count,
                    nil, COMPRESSION_ZLIB
                )
            }
        }
        guard decoded == expectedSize else { return nil }
        return output
    }

    private static func readBytes(_ handle: FileHandle, offset: UInt64, length: Int) -> Data? {
        guard length >= 0 else { return nil }
        do {
            try handle.seek(toOffset: offset)
            guard let data = try handle.read(upToCount: length), data.count == length else { return nil }
            return data
        } catch {
            return nil
        }
    }

    private static func readU16(_ data: Data, _ offset: Int) -> UInt16 {
        UInt16(data[offset]) | (UInt16(data[offset + 1]) << 8)
    }

    private static func readU32(_ data: Data, _ offset: Int) -> UInt32 {
        UInt32(data[offset])
            | (UInt32(data[offset + 1]) << 8)
            | (UInt32(data[offset + 2]) << 16)
            | (UInt32(data[offset + 3]) << 24)
    }

    private static func readU64(_ data: Data, _ offset: Int) -> UInt64 {
        UInt64(readU32(data, offset)) | (UInt64(readU32(data, offset + 4)) << 32)
    }
}
