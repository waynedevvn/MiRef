// Canvas: the frame player (docs/native-canvas.md) and its textures. W11 mounts it:
//   const player = await FramePlayer.create({ host, app, assets: blobStoreSource(platform.blobs, () => boardId), phone });
//   attachInput(surface, app, { onFrames: (f) => player.apply(f) });
//   after App.blobReady(board, hash): player.blobReady(hash); after App.addFont: player.fontsChanged().
export { FramePlayer, type PlayerOptions, type PlayerStats } from './player';
export { blobStoreSource, budgetsFor, lodSide, type AssetSource } from './textures';
export { decodeFrame, Op, Kind, Flag, filterMode, filterParam, type DecodedFrame } from './protocol';
export { Scene } from './scene';
export { mediaLimits, choosePlaying } from './media';
export { zoomStep } from './text';
