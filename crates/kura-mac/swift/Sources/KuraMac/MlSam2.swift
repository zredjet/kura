// Core ML SAM 2.1 tiny による 2 段階クリック選択推論（M32b-3。docs/research/m32b-coreml-spike.md・ADR-288・ADR-290）。
//
// 書き方の規則（Bridge.swift・MlMask.swift・MlLama.swift と同じ）：
// - `!`・`try!`・`as!`・あふれ未検証算術・範囲未検証添字を一切使わない。
// - Core ML / CoreVideo / Foundation の一時オブジェクトはすべて `autoreleasepool { ... }` 内で解放する。
// - `SAM2_1TinyImageEncoderFLOAT16.mlmodelc` は **`.cpuAndNeuralEngine` 厳密固定**。
// - `SAM2_1TinyPromptEncoderFLOAT16.mlmodelc` と `SAM2_1TinyMaskDecoderFLOAT16.mlmodelc` は
//   **`.cpuOnly` 厳密固定**（`.all` は毎回 ~1,065 ms のリロード停止を引き起こすため禁止）。
// - PromptEncoder 出力の複数形キー（`dense_embeddings` / `sparse_embeddings`）を
//   MaskDecoder 入力の単数形キー（`dense_embedding` / `sparse_embedding`）へ厳密写像する。
// - 点数は **`1 <= N <= 14`** 厳密制限（`MaskDecoder.sparse_embedding` は `[1, 2..15, 256]` 列挙型、
//   `PromptEncoder` が `N + 1` トークンを出力するため 14 点が絶対上限）。
// - すべての `MLMultiArray` 読み書きはスコープ付き `withUnsafeBytes` / `withUnsafeMutableBytes`・
//   非重複ストライド検証・非整列安全アクセス・全要素 `isFinite` 検証を通す。
// - モデル欠落・読込失敗は `kuraMismatch` で構造化し、Rust 側で `ModelUnavailable { corrupt: true }` へ写像する。
import CoreML
import CoreVideo
import Darwin
import Foundation
import KuraMacC

private let sam2MaxDim: Int = 16_384
private let sam2MaxPixels: Int = 64_000_000
private let sam2ImageSize: Int = 1024
private let sam2MaskSize: Int = 256
private let sam2MaxPoints: Int = 14
/// 極低確率の背景ノイズ裾（sigmoid 量子化値 1..15、確率 < ~6.1%）を厳密に 0 へ落とす閾値（M2）。
private let sam2LowProbZeroCutoff: UInt8 = 16

private func sam2AddChecked(_ a: Int, _ b: Int) -> Int? {
    let (res, overflow) = a.addingReportingOverflow(b)
    return overflow ? nil : res
}

private let sam2ImageEncoderBundle: String = "SAM2_1TinyImageEncoderFLOAT16.mlmodelc"
private let sam2PromptEncoderBundle: String = "SAM2_1TinyPromptEncoderFLOAT16.mlmodelc"
private let sam2MaskDecoderBundle: String = "SAM2_1TinyMaskDecoderFLOAT16.mlmodelc"

private let sam2FeatsS0File: String = "feats_s0.f16"
private let sam2FeatsS1File: String = "feats_s1.f16"
private let sam2ImageEmbFile: String = "image_embedding.f16"

private let sam2FeatsS0Shape: [Int] = [1, 32, 256, 256]
private let sam2FeatsS1Shape: [Int] = [1, 64, 128, 128]
private let sam2ImageEmbShape: [Int] = [1, 256, 64, 64]

private let sam2FeatsS0Bytes: Int = 32 * 256 * 256 * 2 // 4,194,304 B
private let sam2FeatsS1Bytes: Int = 64 * 128 * 128 * 2 // 2,097,152 B
private let sam2ImageEmbBytes: Int = 256 * 64 * 64 * 2 // 2,097,152 B

/// パス文字列の `lstat` でシンボリックリンクでない通常ディレクトリかを検証する。
private func sam2IsRealDirectory(_ path: String) -> Bool {
    var st = stat()
    guard lstat(path, &st) == 0 else { return false }
    return (st.st_mode & S_IFMT) == S_IFDIR
}

/// IEEE 754 binary16 ビット表現が有限値（Inf / NaN でない）かを判定する。
func sam2IsFiniteFloat16Bits(_ bits: UInt16) -> Bool {
    (bits & 0x7C00) != 0x7C00
}

/// IEEE 754 binary16（`UInt16` ビット表現）を厳密に `Float`（binary32）へ変換する。
func sam2DecodeFloat16Bits(_ bits: UInt16) -> Float {
    let sign = UInt32(bits >> 15) << 31
    let exp = Int((bits >> 10) & 0x1F)
    let frac = UInt32(bits & 0x03FF)
    if exp == 0 {
        if frac == 0 {
            return Float(bitPattern: sign)
        }
        var mant = frac
        var shift = 0
        while (mant & 0x0400) == 0 {
            mant <<= 1
            shift += 1
        }
        mant &= 0x03FF
        let e32 = UInt32(127 - 15 + 1 - shift)
        return Float(bitPattern: sign | (e32 << 23) | (mant << 13))
    }
    if exp == 0x1F {
        let nanBits: UInt32 = frac == 0 ? 0 : (0x0040_0000 | (frac << 13))
        return Float(bitPattern: sign | (0xFF << 23) | nanBits)
    }
    let e32 = UInt32(exp + (127 - 15))
    return Float(bitPattern: sign | (e32 << 23) | (frac << 13))
}

/// `Float`（binary32）を IEEE 754 binary16（round-to-nearest-even）の `UInt16` ビット列へ変換する。
/// NaN / Inf または binary16 表現上限超過時は `nil` を返す。
func sam2EncodeFloatToFloat16Bits(_ value: Float) -> UInt16? {
    guard value.isFinite else { return nil }
    let bits = value.bitPattern
    let sign = UInt16((bits >> 16) & 0x8000)
    let exp = Int((bits >> 23) & 0xFF) - 127
    let mant = bits & 0x007F_FFFF

    if exp > 15 {
        return nil
    }
    if exp < -14 {
        if exp < -25 {
            return sign
        }
        let fullMant = 0x0080_0000 | mant
        let shift = (-14 - exp) + 13
        let half = UInt32(1) << (shift - 1)
        let remMask = (UInt32(1) << shift) - 1
        let rem = fullMant & remMask
        var q = fullMant >> shift
        if rem > half || (rem == half && (q & 1) == 1) {
            q += 1
        }
        return sign | UInt16(q)
    }
    var hExp = UInt32(exp + 15)
    let rem = mant & 0x1FFF
    var q = mant >> 13
    if rem > 0x1000 || (rem == 0x1000 && (q & 1) == 1) {
        q += 1
        if q == 0x0400 {
            q = 0
            hExp += 1
        }
    }
    if hExp >= 31 {
        return nil
    }
    return sign | UInt16(hExp << 10) | UInt16(q)
}

/// 数値安定なシグモイド `1 / (1 + exp(-x))`（負の大きなロジットでも `exp(-x)` あふれを起こさない）。
func sam2StableSigmoid(_ x: Double) -> Double {
    if x >= 0.0 {
        let z = exp(-x)
        return 1.0 / (1.0 + z)
    } else {
        let z = exp(x)
        return z / (1.0 + z)
    }
}

/// 任意次元の `MLMultiArray` ストライド（要素単位）が非負・非重複で、物理バッファ長 `byteCount` に収まるか検証する。
func sam2ValidateNonOverlappingStrides(
    shape: [Int],
    strides: [Int],
    elemSize: Int,
    byteCount: Int
) -> Bool {
    guard !shape.isEmpty, shape.count == strides.count, elemSize > 0, byteCount >= 0 else {
        return false
    }
    var axes: [(len: Int, stride: Int)] = []
    var i = 0
    while i < shape.count {
        let len = shape[i]
        let st = strides[i]
        guard len > 0, st >= 0 else { return false }
        if len > 1 {
            axes.append((len, st))
        }
        i += 1
    }
    axes.sort { $0.stride < $1.stride }
    var span = 1
    for axis in axes {
        guard axis.stride > 0, axis.stride >= span else { return false }
        guard let offsetSpan = mulChecked(axis.len - 1, axis.stride),
              let nextSpan = addChecked(offsetSpan, span)
        else {
            return false
        }
        span = nextSpan
    }
    guard let neededBytes = mulChecked(span, elemSize), neededBytes <= byteCount else {
        return false
    }
    return true
}

/// 4 次元 `MLMultiArray`（`[1, C, H, W]`）から全要素 `isFinite` 検証済みリトルエンディアン Float16 バイト列を取り出す。
func sam2ExtractPackedFloat16(
    from array: MLMultiArray,
    expectedShape: [Int],
    label: String
) throws -> [UInt8] {
    guard expectedShape.count == 4, expectedShape[0] == 1 else {
        throw CodecFailure.invalid("期待テンソル形状が不正です（\(label)）")
    }
    let shape = array.shape.map { $0.intValue }
    guard shape == expectedShape else {
        throw CodecFailure.failed("SAM 2.1 出力テンソル \(label) の形状 \(shape) が想定 \(expectedShape) と一致しません")
    }
    let cCount = expectedShape[1]
    let hCount = expectedShape[2]
    let wCount = expectedShape[3]
    guard let hw = mulChecked(hCount, wCount),
          let totalElems = mulChecked(cCount, hw),
          let totalBytes = mulChecked(totalElems, 2)
    else {
        throw CodecFailure.failed("SAM 2.1 出力テンソル \(label) の要素数があふれました")
    }

    let strides = array.strides.map { $0.intValue }
    let dataType = array.dataType

    return try array.withUnsafeBytes { rawBuf in
        let elemSize: Int
        switch dataType {
        case .float16: elemSize = MemoryLayout<UInt16>.size
        case .float32: elemSize = MemoryLayout<Float>.size
        case .double: elemSize = MemoryLayout<Double>.size
        default:
            throw CodecFailure.unsupported("未対応の SAM 2.1 出力テンソル型です（\(label): \(dataType.rawValue)）")
        }
        guard sam2ValidateNonOverlappingStrides(
            shape: expectedShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 出力テンソル \(label) のストライドまたはバッファ長が不正です")
        }

        let sc = strides[1]
        let sy = strides[2]
        let sx = strides[3]
        var out = [UInt8](repeating: 0, count: totalBytes)
        try out.withUnsafeMutableBufferPointer { dst in
            guard let dstBase = dst.baseAddress else { return }
            var dstIdx = 0
            switch dataType {
            case .float16:
                var c = 0
                while c < cCount {
                    let cOff = c * sc
                    var y = 0
                    while y < hCount {
                        let rowOff = cOff + y * sy
                        var x = 0
                        while x < wCount {
                            let bits = rawBuf.loadUnaligned(
                                fromByteOffset: (rowOff + x * sx) * elemSize,
                                as: UInt16.self
                            )
                            guard sam2IsFiniteFloat16Bits(bits) else {
                                throw CodecFailure.failed("SAM 2.1 埋め込み \(label) に無効な数値（NaN/Inf）が含まれています")
                            }
                            let le = bits.littleEndian
                            dstBase[dstIdx] = UInt8(truncatingIfNeeded: le)
                            dstBase[dstIdx + 1] = UInt8(truncatingIfNeeded: le >> 8)
                            dstIdx += 2
                            x += 1
                        }
                        y += 1
                    }
                    c += 1
                }
            case .float32:
                var c = 0
                while c < cCount {
                    let cOff = c * sc
                    var y = 0
                    while y < hCount {
                        let rowOff = cOff + y * sy
                        var x = 0
                        while x < wCount {
                            let v = rawBuf.loadUnaligned(
                                fromByteOffset: (rowOff + x * sx) * elemSize,
                                as: Float.self
                            )
                            guard let bits = sam2EncodeFloatToFloat16Bits(v) else {
                                throw CodecFailure.failed("SAM 2.1 埋め込み \(label) に無効または範囲外の数値が含まれています")
                            }
                            let le = bits.littleEndian
                            dstBase[dstIdx] = UInt8(truncatingIfNeeded: le)
                            dstBase[dstIdx + 1] = UInt8(truncatingIfNeeded: le >> 8)
                            dstIdx += 2
                            x += 1
                        }
                        y += 1
                    }
                    c += 1
                }
            case .double:
                var c = 0
                while c < cCount {
                    let cOff = c * sc
                    var y = 0
                    while y < hCount {
                        let rowOff = cOff + y * sy
                        var x = 0
                        while x < wCount {
                            let vd = rawBuf.loadUnaligned(
                                fromByteOffset: (rowOff + x * sx) * elemSize,
                                as: Double.self
                            )
                            guard vd.isFinite, let bits = sam2EncodeFloatToFloat16Bits(Float(vd)) else {
                                throw CodecFailure.failed("SAM 2.1 埋め込み \(label) に無効または範囲外の数値が含まれています")
                            }
                            let le = bits.littleEndian
                            dstBase[dstIdx] = UInt8(truncatingIfNeeded: le)
                            dstBase[dstIdx + 1] = UInt8(truncatingIfNeeded: le >> 8)
                            dstIdx += 2
                            x += 1
                        }
                        y += 1
                    }
                    c += 1
                }
            default:
                throw CodecFailure.unsupported("未対応の SAM 2.1 出力テンソル型です（\(label)）")
            }
        }
        return out
    }
}

/// `O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW` (`0600`) でファイルを排他新規作成して全バイトを書き出す。
private func sam2WriteExclusiveFile(atPath path: String, bytes: [UInt8]) throws {
    let fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode_t(0o600))
    guard fd >= 0 else {
        throw CodecFailure.failed("SAM 2.1 埋め込みファイルを作成できません（errno=\(errno)）")
    }
    var completed = false
    defer {
        _ = close(fd)
        if !completed {
            _ = unlink(path)
        }
    }
    try bytes.withUnsafeBytes { raw in
        guard let base = raw.baseAddress else { return }
        var written = 0
        while written < bytes.count {
            let n = write(fd, base.advanced(by: written), bytes.count - written)
            if n < 0 {
                if errno == EINTR {
                    continue
                }
                throw CodecFailure.failed("SAM 2.1 埋め込みファイルを書き込めません（errno=\(errno)）")
            }
            if n == 0 {
                throw CodecFailure.failed("SAM 2.1 埋め込みファイルの書き込みが途中で終了しました")
            }
            written += n
        }
    }
    completed = true
}

/// `O_RDONLY | O_NOFOLLOW | O_NONBLOCK` で通常ファイルを開き、厳密バイト長と全 Float16 要素の `isFinite` を検証して読み込む。
private func sam2ReadExactFloat16File(atPath path: String, expectedBytes: Int, label: String) throws -> [UInt8] {
    let fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
    guard fd >= 0 else {
        throw CodecFailure.invalid("SAM 2.1 埋め込みファイル \(label) を開けません（errno=\(errno)）")
    }
    defer {
        _ = close(fd)
    }
    var st = stat()
    guard fstat(fd, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else {
        throw CodecFailure.invalid("SAM 2.1 埋め込みファイル \(label) が通常ファイルではありません")
    }
    guard Int64(st.st_size) == Int64(expectedBytes) else {
        throw CodecFailure.invalid(
            "SAM 2.1 埋め込みファイル \(label) の大きさが一致しません（期待 \(expectedBytes)、実測 \(st.st_size)）"
        )
    }

    var buf = [UInt8](repeating: 0, count: expectedBytes)
    try buf.withUnsafeMutableBytes { raw in
        guard let base = raw.baseAddress else { return }
        var totalRead = 0
        while totalRead < expectedBytes {
            let n = read(fd, base.advanced(by: totalRead), expectedBytes - totalRead)
            if n < 0 {
                if errno == EINTR {
                    continue
                }
                throw CodecFailure.failed("SAM 2.1 埋め込みファイル \(label) を読めません（errno=\(errno)）")
            }
            if n == 0 {
                throw CodecFailure.invalid("SAM 2.1 埋め込みファイル \(label) が途中で切れました")
            }
            totalRead += n
        }
        var extra: UInt8 = 0
        let tail = withUnsafeMutableBytes(of: &extra) { ptr -> Int in
            guard let p = ptr.baseAddress else { return 0 }
            return read(fd, p, 1)
        }
        if tail != 0 {
            throw CodecFailure.invalid("SAM 2.1 埋め込みファイル \(label) に余分なバイトがあります")
        }
    }

    // 全 Float16 要素が有限値（非 NaN / 非 Inf）であることを検証する
    var off = 0
    while off < expectedBytes {
        let bits = UInt16(buf[off]) | (UInt16(buf[off + 1]) << 8)
        guard sam2IsFiniteFloat16Bits(bits) else {
            throw CodecFailure.invalid("SAM 2.1 埋め込みファイル \(label) に無効な数値（NaN/Inf）が含まれています")
        }
        off += 2
    }
    return buf
}

/// 検証済みリトルエンディアン Float16 バイト列を 4 次元 `MLMultiArray` へ安全に流し込む。
func sam2FillPackedFloat16Array(
    _ array: MLMultiArray,
    expectedShape: [Int],
    packedBytes: [UInt8],
    label: String
) throws {
    guard expectedShape.count == 4, expectedShape[0] == 1 else {
        throw CodecFailure.invalid("期待形状が不正です（\(label)）")
    }
    let actualShape = array.shape.map { $0.intValue }
    guard actualShape == expectedShape else {
        throw CodecFailure.failed("SAM 2.1 埋め込み \(label) の形状 \(actualShape) が想定 \(expectedShape) と一致しません")
    }
    guard array.dataType == .float16 else {
        throw CodecFailure.failed("SAM 2.1 埋め込み \(label) のテンソル型が Float16 ではありません")
    }
    let cCount = expectedShape[1]
    let hCount = expectedShape[2]
    let wCount = expectedShape[3]
    guard let hw = mulChecked(hCount, wCount),
          let totalElems = mulChecked(cCount, hw),
          let expectedBytes = mulChecked(totalElems, 2),
          packedBytes.count == expectedBytes
    else {
        throw CodecFailure.invalid("SAM 2.1 埋め込み \(label) のバイト長が形状と一致しません")
    }

    let elemSize = MemoryLayout<UInt16>.size
    try array.withUnsafeMutableBytes { rawBuf, strides in
        guard sam2ValidateNonOverlappingStrides(
            shape: expectedShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 埋め込み \(label) のストライドまたはバッファ長が不正です")
        }
        let sc = strides[1]
        let sy = strides[2]
        let sx = strides[3]
        packedBytes.withUnsafeBytes { srcRaw in
            var srcOff = 0
            let rowByteLen = wCount * elemSize
            var c = 0
            while c < cCount {
                let cOff = c * sc
                var y = 0
                while y < hCount {
                    let rowOff = cOff + y * sy
                    if sx == 1 {
                        let dstByteOff = rowOff * elemSize
                        rawBuf[dstByteOff..<(dstByteOff + rowByteLen)]
                            .copyBytes(from: srcRaw[srcOff..<(srcOff + rowByteLen)])
                        srcOff += rowByteLen
                    } else {
                        var x = 0
                        while x < wCount {
                            let dstByteOff = (rowOff + x * sx) * elemSize
                            rawBuf[dstByteOff..<(dstByteOff + elemSize)]
                                .copyBytes(from: srcRaw[srcOff..<(srcOff + elemSize)])
                            srcOff += elemSize
                            x += 1
                        }
                    }
                    y += 1
                }
                c += 1
            }
        }
    }
}

/// 埋め込み `.f16` ファイルを読み込み、全要素有限性検証済みの `MLMultiArray` を構築する。
private func sam2LoadEmbeddingMultiArray(
    atPath path: String,
    shape: [Int],
    expectedBytes: Int,
    label: String
) throws -> MLMultiArray {
    let bytes = try sam2ReadExactFloat16File(atPath: path, expectedBytes: expectedBytes, label: label)
    let nsShape = shape.map { NSNumber(value: $0) }
    let array = try MLMultiArray(shape: nsShape, dataType: .float16)
    try sam2FillPackedFloat16Array(array, expectedShape: shape, packedBytes: bytes, label: label)
    return array
}

/// ストレート `Rgba8`（`width × height`, 行幅 `stride`）を純整数・画素中心揃え双線形補間で
/// `1024×1024` `kCVPixelFormatType_32BGRA`（`A=255`）の `CVPixelBuffer` へ変換する。
private func sam2Build1024BgraPixelBuffer(
    rgba: UnsafePointer<UInt8>,
    width: Int,
    height: Int,
    stride: Int
) throws -> CVPixelBuffer {
    var pixelBufferOpt: CVPixelBuffer?
    let attrs: [String: Any] = [
        kCVPixelBufferCGImageCompatibilityKey as String: true,
        kCVPixelBufferCGBitmapContextCompatibilityKey as String: true,
        kCVPixelBufferIOSurfacePropertiesKey as String: [:],
    ]
    let createStatus = CVPixelBufferCreate(
        kCFAllocatorDefault,
        sam2ImageSize,
        sam2ImageSize,
        kCVPixelFormatType_32BGRA,
        attrs as CFDictionary,
        &pixelBufferOpt
    )
    guard createStatus == kCVReturnSuccess, let pb = pixelBufferOpt else {
        throw CodecFailure.failed("SAM 2.1 入力用の 1024×1024 PixelBuffer を作成できません（\(createStatus)）")
    }

    let lockStatus = CVPixelBufferLockBaseAddress(pb, [])
    guard lockStatus == kCVReturnSuccess else {
        throw CodecFailure.failed("SAM 2.1 入力 PixelBuffer をロックできません（\(lockStatus)）")
    }
    defer {
        CVPixelBufferUnlockBaseAddress(pb, [])
    }

    let dstBpr = CVPixelBufferGetBytesPerRow(pb)
    guard !CVPixelBufferIsPlanar(pb),
          let minDstBpr = mulChecked(sam2ImageSize, 4),
          dstBpr >= minDstBpr,
          let _ = mulChecked(sam2ImageSize, dstBpr),
          let dstBaseRaw = CVPixelBufferGetBaseAddress(pb)
    else {
        throw CodecFailure.failed("SAM 2.1 入力 PixelBuffer のレイアウトが不正です")
    }
    let dstBase = dstBaseRaw.assumingMemoryBound(to: UInt8.self)

    let dstW = Int64(sam2ImageSize)
    let dstH = Int64(sam2ImageSize)
    let srcW = Int64(width)
    let srcH = Int64(height)
    let dx: Int64 = 2 * dstW // 2048
    let dy: Int64 = 2 * dstH // 2048
    let den: Int64 = dx * dy // 4,194,304
    let halfDen: Int64 = den / 2 // 2,097,152
    let maxNx: Int64 = 2 * (srcW - 1) * dstW
    let maxNy: Int64 = 2 * (srcH - 1) * dstH
    let lastX = width - 1
    let lastY = height - 1

    var xTaps = [(x0: Int, x1: Int, wx: Int64)](repeating: (0, 0, 0), count: sam2ImageSize)
    var x = 0
    while x < sam2ImageSize {
        let nx = (2 * Int64(x) + 1) * srcW - dstW
        if nx <= 0 {
            xTaps[x] = (0, 0, 0)
        } else if nx >= maxNx {
            xTaps[x] = (lastX, lastX, 0)
        } else {
            let x0 = Int(nx / dx)
            let wx = nx % dx
            xTaps[x] = (x0, x0 + 1, wx)
        }
        x += 1
    }

    var y = 0
    while y < sam2ImageSize {
        let ny = (2 * Int64(y) + 1) * srcH - dstH
        let y0: Int
        let y1: Int
        let wy: Int64
        if ny <= 0 {
            y0 = 0
            y1 = 0
            wy = 0
        } else if ny >= maxNy {
            y0 = lastY
            y1 = lastY
            wy = 0
        } else {
            y0 = Int(ny / dy)
            y1 = y0 + 1
            wy = ny % dy
        }
        let wy0 = dy - wy
        let srcRow0 = y0 * stride
        let srcRow1 = y1 * stride
        let dstRow = y * dstBpr

        var dxIdx = 0
        while dxIdx < sam2ImageSize {
            let tap = xTaps[dxIdx]
            let wx0 = dx - tap.wx
            let w00 = wx0 * wy0
            let w10 = tap.wx * wy0
            let w01 = wx0 * wy
            let w11 = tap.wx * wy

            let o00 = srcRow0 + tap.x0 * 4
            let o10 = srcRow0 + tap.x1 * 4
            let o01 = srcRow1 + tap.x0 * 4
            let o11 = srcRow1 + tap.x1 * 4

            let rNum = Int64(rgba[o00]) * w00
                + Int64(rgba[o10]) * w10
                + Int64(rgba[o01]) * w01
                + Int64(rgba[o11]) * w11
            let gNum = Int64(rgba[o00 + 1]) * w00
                + Int64(rgba[o10 + 1]) * w10
                + Int64(rgba[o01 + 1]) * w01
                + Int64(rgba[o11 + 1]) * w11
            let bNum = Int64(rgba[o00 + 2]) * w00
                + Int64(rgba[o10 + 2]) * w10
                + Int64(rgba[o01 + 2]) * w01
                + Int64(rgba[o11 + 2]) * w11

            let dstOff = dstRow + dxIdx * 4
            // BGRA 順、不透明アルファ A = 255
            dstBase[dstOff] = UInt8(truncatingIfNeeded: (bNum + halfDen) / den)
            dstBase[dstOff + 1] = UInt8(truncatingIfNeeded: (gNum + halfDen) / den)
            dstBase[dstOff + 2] = UInt8(truncatingIfNeeded: (rNum + halfDen) / den)
            dstBase[dstOff + 3] = 255
            dxIdx += 1
        }
        y += 1
    }

    return pb
}

/// クリック点列（`1 <= N <= 14`）を検証し、SAM 2.1 の `[0, 1024]` 座標系へ写像した
/// `points` (`[1, N, 2]` Float16) と `labels` (`[1, N]` Float16) を構築する。
func sam2BuildPromptInputs(
    xs: [Float],
    ys: [Float],
    labels: [Int32],
    srcW: Int,
    srcH: Int
) throws -> (points: MLMultiArray, labels: MLMultiArray) {
    let n = xs.count
    guard n >= 1, n <= sam2MaxPoints, ys.count == n, labels.count == n else {
        throw CodecFailure.invalid("SAM 2.1 のクリック点数は 1〜\(sam2MaxPoints) 点である必要があります（指定: \(n)）")
    }
    guard srcW >= 1, srcH >= 1, srcW <= sam2MaxDim, srcH <= sam2MaxDim else {
        throw CodecFailure.invalid("SAM 2.1 の元画像寸法（\(srcW)×\(srcH)）が範囲外です")
    }

    let maxX = Float(srcW)
    let maxY = Float(srcH)
    var mappedX = [UInt16](repeating: 0, count: n)
    var mappedY = [UInt16](repeating: 0, count: n)
    var mappedL = [UInt16](repeating: 0, count: n)

    var i = 0
    while i < n {
        let x = xs[i]
        let y = ys[i]
        let lbl = labels[i]
        guard x.isFinite, y.isFinite else {
            throw CodecFailure.invalid("SAM 2.1 のクリック座標に無効な数値（NaN/Inf）が含まれています")
        }
        guard x >= 0.0, x <= maxX, y >= 0.0, y <= maxY else {
            throw CodecFailure.invalid("SAM 2.1 のクリック座標（\(x), \(y)）が画像範囲外です")
        }
        guard lbl == 0 || lbl == 1 else {
            throw CodecFailure.invalid("SAM 2.1 のラベルは 0 または 1 である必要があります（指定: \(lbl)）")
        }
        // 連続画像座標系 [0, srcW] × [0, srcH] -> モデル入力座標系 [0, 1024] × [0, 1024]（半画素ズレなし）
        let mx = min(max(Double(x) * Double(sam2ImageSize) / Double(srcW), 0.0), Double(sam2ImageSize))
        let my = min(max(Double(y) * Double(sam2ImageSize) / Double(srcH), 0.0), Double(sam2ImageSize))
        guard let bx = sam2EncodeFloatToFloat16Bits(Float(mx)),
              let by = sam2EncodeFloatToFloat16Bits(Float(my)),
              let bl = sam2EncodeFloatToFloat16Bits(Float(lbl))
        else {
            throw CodecFailure.invalid("SAM 2.1 のプロンプト値を Float16 へ変換できません")
        }
        mappedX[i] = bx
        mappedY[i] = by
        mappedL[i] = bl
        i += 1
    }

    let pointsShape = [1, n, 2]
    let labelsShape = [1, n]
    let pointsArr = try MLMultiArray(shape: [1, NSNumber(value: n), 2], dataType: .float16)
    let labelsArr = try MLMultiArray(shape: [1, NSNumber(value: n)], dataType: .float16)

    let elemSize = MemoryLayout<UInt16>.size
    try pointsArr.withUnsafeMutableBytes { rawBuf, strides in
        guard sam2ValidateNonOverlappingStrides(
            shape: pointsShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 入力 points のストライドが不正です")
        }
        let sn = strides[1]
        let sd = strides[2]
        var idx = 0
        while idx < n {
            var bx = mappedX[idx].littleEndian
            var by = mappedY[idx].littleEndian
            let offX = (idx * sn) * elemSize
            let offY = (idx * sn + sd) * elemSize
            withUnsafeBytes(of: &bx) { src in
                rawBuf[offX..<(offX + elemSize)].copyBytes(from: src)
            }
            withUnsafeBytes(of: &by) { src in
                rawBuf[offY..<(offY + elemSize)].copyBytes(from: src)
            }
            idx += 1
        }
    }

    try labelsArr.withUnsafeMutableBytes { rawBuf, strides in
        guard sam2ValidateNonOverlappingStrides(
            shape: labelsShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 入力 labels のストライドが不正です")
        }
        let sn = strides[1]
        var idx = 0
        while idx < n {
            var bl = mappedL[idx].littleEndian
            let off = (idx * sn) * elemSize
            withUnsafeBytes(of: &bl) { src in
                rawBuf[off..<(off + elemSize)].copyBytes(from: src)
            }
            idx += 1
        }
    }

    return (pointsArr, labelsArr)
}

/// MaskDecoder の出力 `scores` (`[1, 3]`) から全要素 `isFinite` 検証付きで `argmax`（`0..2`）を返す。
func sam2SelectBestMaskIndex(from scoresArray: MLMultiArray) throws -> Int {
    let shape = scoresArray.shape.map { $0.intValue }
    guard shape == [1, 3] else {
        throw CodecFailure.failed("SAM 2.1 の出力 scores 形状 \(shape) が想定 [1, 3] と一致しません")
    }
    let strides = scoresArray.strides.map { $0.intValue }
    let dataType = scoresArray.dataType

    return try scoresArray.withUnsafeBytes { rawBuf in
        let elemSize: Int
        switch dataType {
        case .float16: elemSize = MemoryLayout<UInt16>.size
        case .float32: elemSize = MemoryLayout<Float>.size
        case .double: elemSize = MemoryLayout<Double>.size
        default:
            throw CodecFailure.unsupported("未対応の SAM 2.1 scores データ型です（\(dataType.rawValue)）")
        }
        guard sam2ValidateNonOverlappingStrides(
            shape: [1, 3],
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 scores のストライドまたはバッファ長が不正です")
        }
        let s1 = strides[1]
        var vals = [Double](repeating: 0.0, count: 3)
        var i = 0
        while i < 3 {
            let off = (i * s1) * elemSize
            let v: Double
            switch dataType {
            case .float16:
                let bits = rawBuf.loadUnaligned(fromByteOffset: off, as: UInt16.self)
                let f = sam2DecodeFloat16Bits(bits)
                guard f.isFinite else {
                    throw CodecFailure.failed("SAM 2.1 の scores に無効な数値（NaN/Inf）が含まれています")
                }
                v = Double(f)
            case .float32:
                let f = rawBuf.loadUnaligned(fromByteOffset: off, as: Float.self)
                guard f.isFinite else {
                    throw CodecFailure.failed("SAM 2.1 の scores に無効な数値（NaN/Inf）が含まれています")
                }
                v = Double(f)
            case .double:
                let d = rawBuf.loadUnaligned(fromByteOffset: off, as: Double.self)
                guard d.isFinite else {
                    throw CodecFailure.failed("SAM 2.1 の scores に無効な数値（NaN/Inf）が含まれています")
                }
                v = d
            default:
                throw CodecFailure.unsupported("未対応の SAM 2.1 scores データ型です")
            }
            vals[i] = v
            i += 1
        }
        var best = 0
        if vals[1] > vals[best] { best = 1 }
        if vals[2] > vals[best] { best = 2 }
        return best
    }
}

/// 任意次元 `MLMultiArray` の形状・データ型・非重複ストライド・全論理要素の `isFinite`（パディング領域はスキップ）を検証する。
func sam2ValidateMultiArrayLogicalFinite(
    _ array: MLMultiArray,
    expectedShape: [Int],
    label: String
) throws {
    let shape = array.shape.map { $0.intValue }
    guard shape == expectedShape else {
        throw CodecFailure.failed("SAM 2.1 のテンソル \(label) 形状 \(shape) が想定 \(expectedShape) と一致しません")
    }
    let strides = array.strides.map { $0.intValue }
    let dataType = array.dataType
    let elemSize: Int
    switch dataType {
    case .float16: elemSize = MemoryLayout<UInt16>.size
    case .float32: elemSize = MemoryLayout<Float>.size
    case .double: elemSize = MemoryLayout<Double>.size
    default:
        throw CodecFailure.unsupported("未対応の SAM 2.1 \(label) データ型です（\(dataType.rawValue)）")
    }
    try array.withUnsafeBytes { rawBuf in
        guard sam2ValidateNonOverlappingStrides(
            shape: expectedShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 のテンソル \(label) のストライドまたはバッファ長が不正です")
        }
        let rank = expectedShape.count
        guard rank > 0 else { return }
        var coords = [Int](repeating: 0, count: rank)
        var done = false
        while !done {
            var elemOff = 0
            var d = 0
            while d < rank {
                elemOff += coords[d] * strides[d]
                d += 1
            }
            let byteOff = elemOff * elemSize
            switch dataType {
            case .float16:
                let bits = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: UInt16.self)
                guard sam2IsFiniteFloat16Bits(bits) else {
                    throw CodecFailure.failed("SAM 2.1 のテンソル \(label) に無効な数値（NaN/Inf）が含まれています")
                }
            case .float32:
                let f = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Float.self)
                guard f.isFinite else {
                    throw CodecFailure.failed("SAM 2.1 のテンソル \(label) に無効な数値（NaN/Inf）が含まれています")
                }
            case .double:
                let v = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Double.self)
                guard v.isFinite else {
                    throw CodecFailure.failed("SAM 2.1 のテンソル \(label) に無効な数値（NaN/Inf）が含まれています")
                }
            default:
                throw CodecFailure.unsupported("未対応の SAM 2.1 \(label) データ型です")
            }
            var axis = rank - 1
            while axis >= 0 {
                coords[axis] += 1
                if coords[axis] < expectedShape[axis] {
                    break
                }
                coords[axis] = 0
                if axis == 0 {
                    done = true
                }
                axis -= 1
            }
        }
    }
}

/// MaskDecoder の出力 `low_res_masks` (`[1, 3, 256, 256]`) の全 3 プレーン論理要素を `isFinite` 検証し、
/// 指定インデックス `bestIdx` の `256×256` ロジットへ `sigmoid`＋極低確率裾ゼロ化（`rawQ < 16 → 0`）を適用して `Gray8` を返す。
/// 検出判定には前景確信画素数（`logit > 0 && q >= 128`）を返す。
func sam2ExtractLowResMaskGray8(
    from lowResArray: MLMultiArray,
    bestIdx: Int
) throws -> (bytes: [UInt8], foregroundCount: Int) {
    guard bestIdx >= 0, bestIdx < 3 else {
        throw CodecFailure.invalid("SAM 2.1 マスクインデックスが範囲外です（\(bestIdx)）")
    }
    let expectedShape = [1, 3, sam2MaskSize, sam2MaskSize]
    let shape = lowResArray.shape.map { $0.intValue }
    guard shape == expectedShape else {
        throw CodecFailure.failed("SAM 2.1 の出力 low_res_masks 形状 \(shape) が想定 \(expectedShape) と一致しません")
    }
    let strides = lowResArray.strides.map { $0.intValue }
    let dataType = lowResArray.dataType

    return try lowResArray.withUnsafeBytes { rawBuf in
        let elemSize: Int
        switch dataType {
        case .float16: elemSize = MemoryLayout<UInt16>.size
        case .float32: elemSize = MemoryLayout<Float>.size
        case .double: elemSize = MemoryLayout<Double>.size
        default:
            throw CodecFailure.unsupported("未対応の SAM 2.1 low_res_masks データ型です（\(dataType.rawValue)）")
        }
        guard sam2ValidateNonOverlappingStrides(
            shape: expectedShape,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("SAM 2.1 low_res_masks のストライドまたはバッファ長が不正です")
        }

        let sc = strides[1]
        let sy = strides[2]
        let sx = strides[3]
        let planeLen = sam2MaskSize * sam2MaskSize
        var out = [UInt8](repeating: 0, count: planeLen)
        var foregroundCount = 0

        try out.withUnsafeMutableBufferPointer { dst in
            guard let dstBase = dst.baseAddress else { return }
            var c = 0
            while c < 3 {
                let cOff = c * sc
                let isBest = (c == bestIdx)
                var y = 0
                while y < sam2MaskSize {
                    let rowOff = cOff + y * sy
                    let dstRow = y * sam2MaskSize
                    var x = 0
                    while x < sam2MaskSize {
                        let byteOff = (rowOff + x * sx) * elemSize
                        let logit: Double
                        switch dataType {
                        case .float16:
                            let bits = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: UInt16.self)
                            let f = sam2DecodeFloat16Bits(bits)
                            guard f.isFinite else {
                                throw CodecFailure.failed("SAM 2.1 の出力マスクに無効な数値（NaN/Inf）が含まれています")
                            }
                            logit = Double(f)
                        case .float32:
                            let f = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Float.self)
                            guard f.isFinite else {
                                throw CodecFailure.failed("SAM 2.1 の出力マスクに無効な数値（NaN/Inf）が含まれています")
                            }
                            logit = Double(f)
                        case .double:
                            let d = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Double.self)
                            guard d.isFinite else {
                                throw CodecFailure.failed("SAM 2.1 の出力マスクに無効な数値（NaN/Inf）が含まれています")
                            }
                            logit = d
                        default:
                            throw CodecFailure.unsupported("未対応の SAM 2.1 low_res_masks データ型です")
                        }
                        if isBest {
                            let prob = sam2StableSigmoid(logit)
                            let rawQ = UInt8(clamping: Int((prob * 255.0).rounded()))
                            let q: UInt8 = rawQ < sam2LowProbZeroCutoff ? 0 : rawQ
                            dstBase[dstRow + x] = q
                            if logit > 0.0 && q >= 128 {
                                foregroundCount += 1
                            }
                        }
                        x += 1
                    }
                    y += 1
                }
                c += 1
            }
        }
        return (out, foregroundCount)
    }
}

/// Core ML SAM 2.1 tiny ImageEncoder（`.cpuAndNeuralEngine` 厳密固定）でストレート RGBA8 画像を
/// エンコードし、`out_emb_dir` へ `feats_s0.f16` / `feats_s1.f16` / `image_embedding.f16`（計 8.00 MiB）を書き出す。
@_cdecl("kura_ml_sam2_encode")
public func kuraMlSam2Encode(
    _ modelDirPtr: UnsafePointer<CChar>?,
    _ rgbaStraight: UnsafePointer<UInt8>?,
    _ len: Int64,
    _ width: Int64,
    _ height: Int64,
    _ rowBytes: Int64,
    _ outEmbDirPtr: UnsafePointer<CChar>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    autoreleasepool {
        guard let modelDirPtr, let rgbaStraight, let outEmbDirPtr else {
            writeError("SAM 2.1 エンコードの引数が空です", err, errCap)
            return kuraInvalid
        }
        guard let w = nonNegative(width),
              let h = nonNegative(height),
              let stride = nonNegative(rowBytes),
              let byteLen = nonNegative(len)
        else {
            writeError("SAM 2.1 エンコードの画像寸法または長さが不正です", err, errCap)
            return kuraInvalid
        }
        guard w >= 1, h >= 1, w <= sam2MaxDim, h <= sam2MaxDim,
              let pixels = mulChecked(w, h), pixels <= sam2MaxPixels
        else {
            writeError("SAM 2.1 エンコードの対象寸法（\(w)×\(h)）が範囲外です", err, errCap)
            return kuraInvalid
        }
        // 末尾行パディングなしの RGBA バッファ `(height - 1) * stride + width * 4` も安全に受理する
        guard let minRow = mulChecked(w, 4),
              stride >= minRow,
              let priorRows = mulChecked(h - 1, stride),
              let needed = sam2AddChecked(priorRows, minRow),
              byteLen >= needed
        else {
            writeError("SAM 2.1 エンコードの画素バッファ長が不足しています", err, errCap)
            return kuraInvalid
        }

        let modelDir = String(cString: modelDirPtr)
        guard !modelDir.isEmpty, modelDir.hasPrefix("/"), sam2IsRealDirectory(modelDir) else {
            writeError("SAM 2.1 のモデルディレクトリが見つからないか不正です", err, errCap)
            return kuraMismatch
        }
        let encURL = URL(fileURLWithPath: modelDir, isDirectory: true)
            .appendingPathComponent(sam2ImageEncoderBundle, isDirectory: true)
        guard sam2IsRealDirectory(encURL.path) else {
            writeError("SAM2_1TinyImageEncoderFLOAT16.mlmodelc が見つからないか不正です", err, errCap)
            return kuraMismatch
        }

        let outEmbDir = String(cString: outEmbDirPtr)
        guard !outEmbDir.isEmpty, outEmbDir.hasPrefix("/"), sam2IsRealDirectory(outEmbDir) else {
            writeError("SAM 2.1 の埋め込み出力ディレクトリが不正です", err, errCap)
            return kuraInvalid
        }

        var createdPaths: [String] = []
        do {
            try autoreleasepool {
                let pb = try sam2Build1024BgraPixelBuffer(
                    rgba: rgbaStraight,
                    width: w,
                    height: h,
                    stride: stride
                )

                // ImageEncoder は `.cpuAndNeuralEngine` 厳密固定（M4 Max 30.2 ms load / 120 ms predict / 74.6 MB RSS）
                let config = MLModelConfiguration()
                config.computeUnits = .cpuAndNeuralEngine
                let model: MLModel
                do {
                    model = try MLModel(contentsOf: encURL, configuration: config)
                } catch {
                    throw CodecFailure.mismatch("SAM 2.1 ImageEncoder モデルを読み込めません: \(error.localizedDescription)")
                }

                let inputProvider = try MLDictionaryFeatureProvider(dictionary: [
                    "image": MLFeatureValue(pixelBuffer: pb),
                ])
                let output = try model.prediction(from: inputProvider)

                guard let featsS0Arr = output.featureValue(for: "feats_s0")?.multiArrayValue,
                      let featsS1Arr = output.featureValue(for: "feats_s1")?.multiArrayValue,
                      let imageEmbArr = output.featureValue(for: "image_embedding")?.multiArrayValue
                else {
                    throw CodecFailure.failed("SAM 2.1 ImageEncoder の必須出力テンソルが不足しています")
                }

                let s0Bytes = try sam2ExtractPackedFloat16(
                    from: featsS0Arr,
                    expectedShape: sam2FeatsS0Shape,
                    label: "feats_s0"
                )
                let s1Bytes = try sam2ExtractPackedFloat16(
                    from: featsS1Arr,
                    expectedShape: sam2FeatsS1Shape,
                    label: "feats_s1"
                )
                let embBytes = try sam2ExtractPackedFloat16(
                    from: imageEmbArr,
                    expectedShape: sam2ImageEmbShape,
                    label: "image_embedding"
                )
                guard s0Bytes.count == sam2FeatsS0Bytes,
                      s1Bytes.count == sam2FeatsS1Bytes,
                      embBytes.count == sam2ImageEmbBytes
                else {
                    throw CodecFailure.failed("SAM 2.1 埋め込みバイト長が期待値と一致しません")
                }

                let outURL = URL(fileURLWithPath: outEmbDir, isDirectory: true)
                let files: [(String, [UInt8])] = [
                    (outURL.appendingPathComponent(sam2FeatsS0File).path, s0Bytes),
                    (outURL.appendingPathComponent(sam2FeatsS1File).path, s1Bytes),
                    (outURL.appendingPathComponent(sam2ImageEmbFile).path, embBytes),
                ]
                for (path, data) in files {
                    try sam2WriteExclusiveFile(atPath: path, bytes: data)
                    createdPaths.append(path)
                }
            }
            return kuraOK
        } catch let failure as CodecFailure {
            for p in createdPaths { _ = unlink(p) }
            return report(failure, err, errCap)
        } catch {
            for p in createdPaths { _ = unlink(p) }
            writeError("Core ML SAM 2.1 ImageEncoder の実行に失敗しました: \(error.localizedDescription)", err, errCap)
            return kuraFailed
        }
    }
}

/// Core ML SAM 2.1 tiny PromptEncoder + MaskDecoder（ともに `.cpuOnly` 厳密固定）で
/// `emb_dir` の 8.00 MiB 埋め込みと点プロンプト（`1..=14` 点）から `256×256` `Gray8` マスクを生成し、
/// `MlMaskHandle`（`kura_ml_mask_copy` / `kura_ml_mask_close` 共通）を返す。
@_cdecl("kura_ml_sam2_decode")
public func kuraMlSam2Decode(
    _ modelDirPtr: UnsafePointer<CChar>?,
    _ embDirPtr: UnsafePointer<CChar>?,
    _ srcW: Int64,
    _ srcH: Int64,
    _ xsPtr: UnsafePointer<Float>?,
    _ ysPtr: UnsafePointer<Float>?,
    _ labelsPtr: UnsafePointer<Int32>?,
    _ pointCount: Int64,
    _ outW: UnsafeMutablePointer<UInt32>?,
    _ outH: UnsafeMutablePointer<UInt32>?,
    _ outFound: UnsafeMutablePointer<Int32>?,
    _ status: UnsafeMutablePointer<Int32>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> UnsafeMutableRawPointer? {
    autoreleasepool {
        guard let outW, let outH, let outFound, let status else {
            writeError("SAM 2.1 デコードの出力先ポインタがありません", err, errCap)
            return nil
        }
        outW.pointee = 0
        outH.pointee = 0
        outFound.pointee = 0
        status.pointee = kuraInvalid

        guard let modelDirPtr, let embDirPtr, let xsPtr, let ysPtr, let labelsPtr else {
            writeError("SAM 2.1 デコードの引数が空です", err, errCap)
            return nil
        }
        guard let w = nonNegative(srcW),
              let h = nonNegative(srcH),
              w >= 1, h >= 1, w <= sam2MaxDim, h <= sam2MaxDim,
              let pixels = mulChecked(w, h), pixels <= sam2MaxPixels
        else {
            writeError("SAM 2.1 デコードの元画像寸法（\(srcW)×\(srcH)）が範囲外です", err, errCap)
            return nil
        }
        guard let n = nonNegative(pointCount), n >= 1, n <= sam2MaxPoints else {
            writeError("SAM 2.1 のクリック点数は 1〜\(sam2MaxPoints) 点である必要があります（指定: \(pointCount)）", err, errCap)
            return nil
        }

        let modelDir = String(cString: modelDirPtr)
        guard !modelDir.isEmpty, modelDir.hasPrefix("/"), sam2IsRealDirectory(modelDir) else {
            status.pointee = kuraMismatch
            writeError("SAM 2.1 のモデルディレクトリが見つからないか不正です", err, errCap)
            return nil
        }
        let modelURL = URL(fileURLWithPath: modelDir, isDirectory: true)
        let promptURL = modelURL.appendingPathComponent(sam2PromptEncoderBundle, isDirectory: true)
        let decoderURL = modelURL.appendingPathComponent(sam2MaskDecoderBundle, isDirectory: true)
        guard sam2IsRealDirectory(promptURL.path) else {
            status.pointee = kuraMismatch
            writeError("SAM2_1TinyPromptEncoderFLOAT16.mlmodelc が見つからないか不正です", err, errCap)
            return nil
        }
        guard sam2IsRealDirectory(decoderURL.path) else {
            status.pointee = kuraMismatch
            writeError("SAM2_1TinyMaskDecoderFLOAT16.mlmodelc が見つからないか不正です", err, errCap)
            return nil
        }

        let embDir = String(cString: embDirPtr)
        guard !embDir.isEmpty, embDir.hasPrefix("/"), sam2IsRealDirectory(embDir) else {
            writeError("SAM 2.1 の埋め込みキャッシュディレクトリが不正です", err, errCap)
            return nil
        }

        var xs = [Float](repeating: 0.0, count: n)
        var ys = [Float](repeating: 0.0, count: n)
        var labels = [Int32](repeating: 0, count: n)
        var i = 0
        while i < n {
            xs[i] = xsPtr[i]
            ys[i] = ysPtr[i]
            labels[i] = labelsPtr[i]
            i += 1
        }

        do {
            let (maskBytes, foregroundCount): ([UInt8], Int) = try autoreleasepool {
                let (pointsArr, labelsArr) = try sam2BuildPromptInputs(
                    xs: xs,
                    ys: ys,
                    labels: labels,
                    srcW: w,
                    srcH: h
                )

                let embURL = URL(fileURLWithPath: embDir, isDirectory: true)
                let featsS0 = try sam2LoadEmbeddingMultiArray(
                    atPath: embURL.appendingPathComponent(sam2FeatsS0File).path,
                    shape: sam2FeatsS0Shape,
                    expectedBytes: sam2FeatsS0Bytes,
                    label: sam2FeatsS0File
                )
                let featsS1 = try sam2LoadEmbeddingMultiArray(
                    atPath: embURL.appendingPathComponent(sam2FeatsS1File).path,
                    shape: sam2FeatsS1Shape,
                    expectedBytes: sam2FeatsS1Bytes,
                    label: sam2FeatsS1File
                )
                let imageEmb = try sam2LoadEmbeddingMultiArray(
                    atPath: embURL.appendingPathComponent(sam2ImageEmbFile).path,
                    shape: sam2ImageEmbShape,
                    expectedBytes: sam2ImageEmbBytes,
                    label: sam2ImageEmbFile
                )

                // PromptEncoder + MaskDecoder は `.cpuOnly` 厳密固定（`.all` の ~1,065 ms 停止を回避）
                let cpuConfig = MLModelConfiguration()
                cpuConfig.computeUnits = .cpuOnly

                let promptModel: MLModel
                do {
                    promptModel = try MLModel(contentsOf: promptURL, configuration: cpuConfig)
                } catch {
                    throw CodecFailure.mismatch("SAM 2.1 PromptEncoder モデルを読み込めません: \(error.localizedDescription)")
                }
                let decoderModel: MLModel
                do {
                    decoderModel = try MLModel(contentsOf: decoderURL, configuration: cpuConfig)
                } catch {
                    throw CodecFailure.mismatch("SAM 2.1 MaskDecoder モデルを読み込めません: \(error.localizedDescription)")
                }

                let promptIn = try MLDictionaryFeatureProvider(dictionary: [
                    "points": MLFeatureValue(multiArray: pointsArr),
                    "labels": MLFeatureValue(multiArray: labelsArr),
                ])
                let promptOut = try promptModel.prediction(from: promptIn)
                // 重要：PromptEncoder 出力は複数形（dense_embeddings / sparse_embeddings）
                guard let denseEmbeddings = promptOut.featureValue(for: "dense_embeddings")?.multiArrayValue,
                      let sparseEmbeddings = promptOut.featureValue(for: "sparse_embeddings")?.multiArrayValue
                else {
                    throw CodecFailure.failed("SAM 2.1 PromptEncoder の出力 feature（dense_embeddings / sparse_embeddings）が見つかりません")
                }
                try sam2ValidateMultiArrayLogicalFinite(
                    denseEmbeddings,
                    expectedShape: sam2ImageEmbShape,
                    label: "dense_embeddings"
                )
                try sam2ValidateMultiArrayLogicalFinite(
                    sparseEmbeddings,
                    expectedShape: [1, n + 1, 256],
                    label: "sparse_embeddings"
                )

                // 重要：MaskDecoder 入力は単数形（dense_embedding / sparse_embedding）
                let decIn = try MLDictionaryFeatureProvider(dictionary: [
                    "dense_embedding": MLFeatureValue(multiArray: denseEmbeddings),
                    "sparse_embedding": MLFeatureValue(multiArray: sparseEmbeddings),
                    "feats_s0": MLFeatureValue(multiArray: featsS0),
                    "feats_s1": MLFeatureValue(multiArray: featsS1),
                    "image_embedding": MLFeatureValue(multiArray: imageEmb),
                ])
                let decOut = try decoderModel.prediction(from: decIn)
                guard let scoresArr = decOut.featureValue(for: "scores")?.multiArrayValue,
                      let lowResArr = decOut.featureValue(for: "low_res_masks")?.multiArrayValue
                else {
                    throw CodecFailure.failed("SAM 2.1 MaskDecoder の出力 feature（scores / low_res_masks）が見つかりません")
                }

                let bestIdx = try sam2SelectBestMaskIndex(from: scoresArr)
                return try sam2ExtractLowResMaskGray8(from: lowResArr, bestIdx: bestIdx)
            }

            guard foregroundCount > 0 else {
                status.pointee = kuraOK
                outFound.pointee = 0
                return nil
            }
            guard let mw = UInt32(exactly: sam2MaskSize),
                  let mh = UInt32(exactly: sam2MaskSize)
            else {
                status.pointee = kuraFailed
                writeError("出力マスク寸法を 32 ビット整数に変換できません", err, errCap)
                return nil
            }
            let handle = MlMaskHandle(bytes: maskBytes)
            handleOpened()
            outW.pointee = mw
            outH.pointee = mh
            outFound.pointee = 1
            status.pointee = kuraOK
            return Unmanaged.passRetained(handle).toOpaque()
        } catch let failure as CodecFailure {
            status.pointee = failure.status
            writeError(failure.message, err, errCap)
            return nil
        } catch {
            status.pointee = kuraFailed
            writeError("Core ML SAM 2.1 デコードに失敗しました: \(error.localizedDescription)", err, errCap)
            return nil
        }
    }
}
