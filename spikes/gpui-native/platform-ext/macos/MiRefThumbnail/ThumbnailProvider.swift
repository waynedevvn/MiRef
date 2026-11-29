import CoreGraphics
import Foundation
import ImageIO
import QuickLookThumbnailing

/// Quick Look thumbnail provider for `.mir` board bundles.
final class ThumbnailProvider: QLThumbnailProvider {
    override func provideThumbnail(
        for request: QLFileThumbnailRequest,
        _ handler: @escaping (QLThumbnailReply?, Error?) -> Void
    ) {
        guard let pngData = ZipReader.extractEntry(named: "thumbnail.png", from: request.fileURL),
              let source = CGImageSourceCreateWithData(pngData as CFData, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
              image.width > 0, image.height > 0
        else {
            handler(nil, NSError(domain: "app.miref.thumbnail", code: 1, userInfo: nil))
            return
        }

        let maxSize = request.maximumSize
        guard maxSize.width > 0, maxSize.height > 0 else {
            handler(nil, NSError(domain: "app.miref.thumbnail", code: 2, userInfo: nil))
            return
        }
        let imgW = CGFloat(image.width)
        let imgH = CGFloat(image.height)
        let scale = min(maxSize.width / imgW, maxSize.height / imgH)
        let contextSize = CGSize(
            width: max(1, (imgW * scale).rounded(.down)),
            height: max(1, (imgH * scale).rounded(.down))
        )

        let reply = QLThumbnailReply(contextSize: contextSize) { ctx in
            ctx.interpolationQuality = .high
            ctx.draw(image, in: CGRect(origin: .zero, size: contextSize))
            return true
        }
        handler(reply, nil)
    }
}
