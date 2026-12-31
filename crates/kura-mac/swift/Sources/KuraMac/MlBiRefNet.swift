// Core ML BiRefNet-lite による高精度背景削除・切り抜き推論（M32b-4。docs/research/m32b-coreml-spike.md・ADR-288・ADR-291）。
//
// 書き方の規則（Bridge.swift・MlMask.swift・MlLama.swift・MlSam2.swift と同じ）：
// - `!`・`try!`・`as!`・あふれ未検証算術・範囲未検証添字を一切使わない。
// - Core ML / Foundation の一時オブジェクトはすべて `autoreleasepool { ... }` 内で解放する。
// - `birefnet-lite.mlmodelc` は **`.cpuAndGPU` 厳密固定**（M4 Max スパイク: ロード 86.1ms・推論 73.3ms・ピーク 239.5MB）。
// - 入力 `image` は `[1, 3, 1024, 1024]` `Float32`（ストレート RGB を ImageNet 正規化、`a == 0` は `[0, 0, 0]`）。
// - 出力 `logits` は `[1, 1, 1024, 1024]` `Float32`（`Float16` にも対応）を数値安定 sigmoid → `u8` へ量子化する。
//   半透明の髪・毛などのエッジ（`3..=254`）を保持し、極低確率背景ノイズ（`rawQ < 3`）のみ厳密に `0` へ落とす。
// - 非空判定は `logit > 0 && rawQ >= 128` の画素が 1 つ以上存在することを必須とする。
// - すべての `MLMultiArray` 読み書きはスコープ付き `withUnsafeBytes` / `withUnsafeMutableBytes`・
//   非重複ストライド検証（単一軸 `sc == 0` 対応）・非整列安全アクセス・全要素 `isFinite` 検証を通す。
// - モデル欠落・読込失敗は `kuraMismatch` で構造化し、Rust 側で `ModelUnavailable { corrupt: true }` へ写像する。
import CoreML
import Darwin
import Foundation
import KuraMacC

let birefnetSize: Int = 1024
let birefnetPlaneLen: Int = birefnetSize * birefnetSize
let birefnetRgbLen: Int = 3 * birefnetPlaneLen
let birefnetBundleName: String = "birefnet-lite.mlmodelc"
private let birefnetMaxDim: Int = 16_384
private let birefnetMaxPixels: Int = 64_000_000
/// 極低確率の背景ノイズ（sigmoid < ~0.01、量子化値 0..2）のみ厳密に 0 へ落とす閾値。
let birefnetLowProbZeroCutoff: UInt8 = 3

private let birefnetMeanR: Double = 0.485
private let birefnetMeanG: Double = 0.456
private let birefnetMeanB: Double = 0.406
private let birefnetStdR: Double = 0.229
private let birefnetStdG: Double = 0.224
private let birefnetStdB: Double = 0.225

private func birefnetAddChecked(_ a: Int, _ b: Int) -> Int? {
    let (res, overflow) = a.addingReportingOverflow(b)
    return overflow ? nil : res
}

private func birefnetIsRealDirectory(_ path: String) -> Bool {
    var st = stat()
    guard lstat(path, &st) == 0 else { return false }
    return (st.st_mode & S_IFMT) == S_IFDIR
}

/// 入力ストレート RGBA8 の寸法・行幅・タイト最終行バッファ長を検証する。
func birefnetValidateRgbaLayout(width: Int, height: Int, rowBytes: Int, byteCount: Int) -> Bool {
    guard width > 0, height > 0, width <= birefnetMaxDim, height <= birefnetMaxDim,
          let pixels = mulChecked(width, height), pixels <= birefnetMaxPixels,
          let minRowBytes = mulChecked(width, 4),
          rowBytes >= minRowBytes,
          let prevRowsBytes = mulChecked(height - 1, rowBytes),
          let requiredBytes = birefnetAddChecked(prevRowsBytes, minRowBytes)
    else {
        return false
    }
    return byteCount >= requiredBytes
}

/// 4 次元 `MLMultiArray`（`[1, channels, height, width]`）のストライド（要素単位）を検証し、正かつ非重複かを返す。
/// 単一チャネル（`channels == 1`）の `sc == 0` やタイト最終行のパディング無し終端を許容する。
func birefnetValidateNonOverlapping3DStrides(
    channels: Int,
    height: Int,
    width: Int,
    strides: [Int],
    elemSize: Int,
    byteCount: Int
) -> (Int, Int, Int)? {
    guard strides.count == 4, channels > 0, height > 0, width > 0, elemSize > 0 else {
        return nil
    }
    let sc = strides[1]
    let sy = strides[2]
    let sx = strides[3]
    guard sc >= 0, sy >= 0, sx >= 0 else { return nil }

    var axes: [(len: Int, stride: Int)] = [
        (channels, sc),
        (height, sy),
        (width, sx),
    ].filter { $0.len > 1 }
    axes.sort { $0.stride < $1.stride }

    var span = 1
    for axis in axes {
        guard axis.stride > 0, axis.stride >= span else { return nil }
        guard let offsetSpan = mulChecked(axis.len - 1, axis.stride),
              let nextSpan = birefnetAddChecked(offsetSpan, span)
        else {
            return nil
        }
        span = nextSpan
    }

    guard let neededBytes = mulChecked(span, elemSize), neededBytes <= byteCount else {
        return nil
    }
    return (sc, sy, sx)
}

/// 1 軸分のリサイズ重み区間（`src > dst` はボックス／エリア平均、`src == dst` は恒等、`src < dst` は双線形）。
private struct AxisWeights {
    let start: Int
    let weights: [Double]
}

private func birefnetBuildAxisWeights(src: Int, dst: Int) -> [AxisWeights] {
    var table: [AxisWeights] = []
    table.reserveCapacity(dst)
    if src == dst {
        var i = 0
        while i < dst {
            table.append(AxisWeights(start: i, weights: [1.0]))
            i += 1
        }
        return table
    }
    if src > dst {
        let scale = Double(src) / Double(dst)
        var i = 0
        while i < dst {
            let s0 = Double(i) * scale
            let s1 = Double(i + 1) * scale
            let span = s1 - s0
            let i0 = max(0, Int(floor(s0)))
            let i1 = min(src, Int(ceil(s1)))
            var ws: [Double] = []
            ws.reserveCapacity(max(1, i1 - i0))
            var k = i0
            while k < i1 {
                let lo = max(s0, Double(k))
                let hi = min(s1, Double(k + 1))
                ws.append(max(0.0, hi - lo) / span)
                k += 1
            }
            table.append(AxisWeights(start: i0, weights: ws))
            i += 1
        }
        return table
    }
    // src < dst：画素中心基準の双線形補間
    var i = 0
    while i < dst {
        let pos = ((Double(i) + 0.5) * Double(src) / Double(dst)) - 0.5
        let clamped = min(max(pos, 0.0), Double(src - 1))
        let lo = Int(floor(clamped))
        let hi = min(lo + 1, src - 1)
        let frac = clamped - Double(lo)
        if lo == hi || frac == 0.0 {
            table.append(AxisWeights(start: lo, weights: [1.0]))
        } else {
            table.append(AxisWeights(start: lo, weights: [1.0 - frac, frac]))
        }
        i += 1
    }
    return table
}

/// ストレート RGBA8（`width × height`, `rowBytes`）を `targetSize × targetSize` の
/// ImageNet 正規化済み CHW `Float32` 配列（`3 * targetSize * targetSize`）へ変換する。
/// 透明画素（`a == 0`）は RGB `[0, 0, 0]` として扱う。
func birefnetResizeNormalizeToChw(
    rgba: UnsafeRawPointer,
    byteCount: Int,
    width: Int,
    height: Int,
    rowBytes: Int,
    targetSize: Int = birefnetSize
) throws -> [Float] {
    guard targetSize > 0,
          let planeLen = mulChecked(targetSize, targetSize),
          let totalFloats = mulChecked(3, planeLen),
          birefnetValidateRgbaLayout(width: width, height: height, rowBytes: rowBytes, byteCount: byteCount)
    else {
        throw CodecFailure.invalid("BiRefNet の入力 RGBA8 バッファまたは寸法が不正です")
    }

    let xTable = birefnetBuildAxisWeights(src: width, dst: targetSize)
    let yTable = birefnetBuildAxisWeights(src: height, dst: targetSize)
    var out = [Float](repeating: 0.0, count: totalFloats)
    let bytes = UnsafeRawBufferPointer(start: rgba, count: byteCount)

    var dy = 0
    while dy < targetSize {
        let wyEntry = yTable[dy]
        let dstRow = dy * targetSize
        var dx = 0
        while dx < targetSize {
            let wxEntry = xTable[dx]
            var accR = 0.0
            var accG = 0.0
            var accB = 0.0
            var ky = 0
            while ky < wyEntry.weights.count {
                let wy = wyEntry.weights[ky]
                let sy = wyEntry.start + ky
                let rowOff = sy * rowBytes
                var kx = 0
                while kx < wxEntry.weights.count {
                    let w = wy * wxEntry.weights[kx]
                    let sx = wxEntry.start + kx
                    let off = rowOff + sx * 4
                    let a = bytes[off + 3]
                    if a != 0 {
                        accR += (Double(bytes[off]) / 255.0) * w
                        accG += (Double(bytes[off + 1]) / 255.0) * w
                        accB += (Double(bytes[off + 2]) / 255.0) * w
                    }
                    kx += 1
                }
                ky += 1
            }
            let idx = dstRow + dx
            out[idx] = Float((accR - birefnetMeanR) / birefnetStdR)
            out[planeLen + idx] = Float((accG - birefnetMeanG) / birefnetStdG)
            out[2 * planeLen + idx] = Float((accB - birefnetMeanB) / birefnetStdB)
            dx += 1
        }
        dy += 1
    }
    return out
}

/// ImageNet 正規化済み CHW `Float32` 配列を `image` `MLMultiArray`（`[1, 3, 1024, 1024]`）へ書き込む。
func birefnetFillImageTensor(into array: MLMultiArray, chw: [Float], size: Int = birefnetSize) throws {
    let shape = array.shape
    guard array.dataType == .float32,
          shape.count == 4,
          shape[0].intValue == 1,
          shape[1].intValue == 3,
          shape[2].intValue == size,
          shape[3].intValue == size,
          let planeLen = mulChecked(size, size),
          let expected = mulChecked(3, planeLen),
          chw.count == expected
    else {
        throw CodecFailure.failed("BiRefNet の入力テンソル形状または要素数が不正です")
    }

    let elemSize = MemoryLayout<Float>.size
    try array.withUnsafeMutableBytes { rawBuf, strides in
        guard let (sc, sy, sx) = birefnetValidateNonOverlapping3DStrides(
            channels: 3,
            height: size,
            width: size,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("BiRefNet の入力テンソルストライドまたはバッファ長が不正です")
        }

        try chw.withUnsafeBytes { srcRaw in
            var c = 0
            while c < 3 {
                let srcC = c * planeLen
                let dstC = c * sc
                var y = 0
                while y < size {
                    let srcRow = srcC + y * size
                    let dstRow = dstC + y * sy
                    if sx == 1 {
                        var x = 0
                        while x < size {
                            guard chw[srcRow + x].isFinite else {
                                throw CodecFailure.invalid("BiRefNet 入力テンソルに無効な数値（NaN/Inf）が含まれています")
                            }
                            x += 1
                        }
                        let srcByteStart = srcRow * elemSize
                        let rowByteLen = size * elemSize
                        let dstByteStart = dstRow * elemSize
                        rawBuf[dstByteStart..<(dstByteStart + rowByteLen)].copyBytes(
                            from: srcRaw[srcByteStart..<(srcByteStart + rowByteLen)]
                        )
                    } else {
                        var x = 0
                        while x < size {
                            var v = chw[srcRow + x]
                            guard v.isFinite else {
                                throw CodecFailure.invalid("BiRefNet 入力テンソルに無効な数値（NaN/Inf）が含まれています")
                            }
                            let byteOff = (dstRow + x * sx) * elemSize
                            withUnsafeBytes(of: &v) { valBytes in
                                rawBuf[byteOff..<(byteOff + elemSize)].copyBytes(from: valBytes)
                            }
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

/// `logits` `MLMultiArray`（`[1, 1, size, size]`、`Float32` / `Float16`）を検証・量子化し、
/// `(gray8Bytes, solidForegroundCount)` を返す。
/// - 全要素の `isFinite` を厳密検証（NaN / Inf が 1 つでもあれば `CodecFailure.failed`）。
/// - 数値安定 sigmoid → `rawQ = round(prob * 255)`。
/// - 半透明エッジ `3..=254` を保持し、`rawQ < 3` の極低ノイズのみ `0` へ落とす。
/// - `solidForegroundCount` は `logit > 0 && rawQ >= 128` を満たす画素数（0 なら未検出 `Empty`）。
func birefnetExtractLogitsMask(from array: MLMultiArray, size: Int = birefnetSize) throws -> ([UInt8], Int) {
    let shape = array.shape
    guard shape.count == 4,
          shape[0].intValue == 1,
          shape[1].intValue == 1,
          shape[2].intValue == size,
          shape[3].intValue == size,
          let planeLen = mulChecked(size, size)
    else {
        throw CodecFailure.failed("BiRefNet の出力テンソル形状が想定（[1, 1, \(size), \(size)]）と一致しません")
    }
    let strides = array.strides.map { $0.intValue }
    let dataType = array.dataType

    return try array.withUnsafeBytes { rawBuf in
        let elemSize: Int
        switch dataType {
        case .float32: elemSize = MemoryLayout<Float>.size
        case .float16: elemSize = MemoryLayout<UInt16>.size
        case .double: elemSize = MemoryLayout<Double>.size
        default:
            throw CodecFailure.unsupported("未対応の BiRefNet 出力データ型です（\(dataType.rawValue)）")
        }

        guard let (_, sy, sx) = birefnetValidateNonOverlapping3DStrides(
            channels: 1,
            height: size,
            width: size,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("BiRefNet の出力テンソルストライドまたはバッファ長が不正です")
        }

        var out = [UInt8](repeating: 0, count: planeLen)
        var solidCount = 0

        var y = 0
        while y < size {
            let srcRow = y * sy
            let dstRow = y * size
            var x = 0
            while x < size {
                let byteOff = (srcRow + x * sx) * elemSize
                let logit: Double
                switch dataType {
                case .float32:
                    let v = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Float.self)
                    guard v.isFinite else {
                        throw CodecFailure.failed("BiRefNet 出力テンソルに無効な数値（NaN/Inf）が含まれています")
                    }
                    logit = Double(v)
                case .float16:
                    let bits = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: UInt16.self)
                    guard sam2IsFiniteFloat16Bits(bits) else {
                        throw CodecFailure.failed("BiRefNet 出力テンソルに無効な数値（NaN/Inf）が含まれています")
                    }
                    let v = sam2DecodeFloat16Bits(bits)
                    guard v.isFinite else {
                        throw CodecFailure.failed("BiRefNet 出力テンソルに無効な数値（NaN/Inf）が含まれています")
                    }
                    logit = Double(v)
                case .double:
                    let v = rawBuf.loadUnaligned(fromByteOffset: byteOff, as: Double.self)
                    guard v.isFinite else {
                        throw CodecFailure.failed("BiRefNet 出力テンソルに無効な数値（NaN/Inf）が含まれています")
                    }
                    logit = v
                default:
                    throw CodecFailure.unsupported("未対応の BiRefNet 出力データ型です（\(dataType.rawValue)）")
                }

                let prob = sam2StableSigmoid(logit)
                let rawQ = UInt8(clamping: Int((prob * 255.0).rounded()))
                if logit > 0.0 && rawQ >= 128 {
                    solidCount += 1
                }
                out[dstRow + x] = rawQ < birefnetLowProbZeroCutoff ? 0 : rawQ
                x += 1
            }
            y += 1
        }
        return (out, solidCount)
    }
}

/// Core ML BiRefNet-lite（`.cpuAndGPU` 厳密固定）でストレート RGBA8 画像から `1024×1024` Gray8 マスクを生成する。
/// 成功かつ非空のとき `MlMaskHandle` を返す（`kura_ml_mask_copy` / `kura_ml_mask_close` で取得・解放）。
/// 未検出時は `out_found = 0`・`status = KURA_OK` で `NULL`、モデル欠落・読込失敗時は `KURA_MISMATCH`。
@_cdecl("kura_ml_birefnet_run")
public func kuraMlBirefnetRun(
    _ modelDirPtr: UnsafePointer<CChar>?,
    _ rgbaPtr: UnsafePointer<UInt8>?,
    _ len: Int64,
    _ width: Int64,
    _ height: Int64,
    _ rowBytes: Int64,
    _ outW: UnsafeMutablePointer<UInt32>?,
    _ outH: UnsafeMutablePointer<UInt32>?,
    _ outFound: UnsafeMutablePointer<Int32>?,
    _ status: UnsafeMutablePointer<Int32>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> UnsafeMutableRawPointer? {
    autoreleasepool {
        guard let status else {
            writeError("BiRefNet 出力ポインタが不正です", err, errCap)
            return nil
        }
        status.pointee = kuraInvalid
        guard let outW, let outH, let outFound else {
            writeError("BiRefNet 出力ポインタが不正です", err, errCap)
            return nil
        }
        outW.pointee = 0
        outH.pointee = 0
        outFound.pointee = 0

        guard let modelDirPtr, let rgbaPtr,
              let byteLen = nonNegative(len),
              let w = nonNegative(width),
              let h = nonNegative(height),
              let stride = nonNegative(rowBytes),
              birefnetValidateRgbaLayout(width: w, height: h, rowBytes: stride, byteCount: byteLen)
        else {
            writeError("BiRefNet の入力引数またはバッファ長が不正です", err, errCap)
            return nil
        }

        let modelDir = String(cString: modelDirPtr)
        guard !modelDir.isEmpty, modelDir.hasPrefix("/"), birefnetIsRealDirectory(modelDir) else {
            status.pointee = kuraMismatch
            writeError("BiRefNet モデルディレクトリが見つからないか不正です", err, errCap)
            return nil
        }
        let bundleURL = URL(fileURLWithPath: modelDir, isDirectory: true)
            .appendingPathComponent(birefnetBundleName, isDirectory: true)
        guard birefnetIsRealDirectory(bundleURL.path) else {
            status.pointee = kuraMismatch
            writeError("birefnet-lite.mlmodelc が見つからないか不正です", err, errCap)
            return nil
        }

        do {
            let (maskBytes, solidCount): ([UInt8], Int) = try autoreleasepool {
                let chw = try birefnetResizeNormalizeToChw(
                    rgba: UnsafeRawPointer(rgbaPtr),
                    byteCount: byteLen,
                    width: w,
                    height: h,
                    rowBytes: stride,
                    targetSize: birefnetSize
                )
                let imageArray = try MLMultiArray(
                    shape: [1, 3, NSNumber(value: birefnetSize), NSNumber(value: birefnetSize)],
                    dataType: .float32
                )
                try birefnetFillImageTensor(into: imageArray, chw: chw, size: birefnetSize)

                // BiRefNet-lite は `.cpuAndGPU` 厳密固定（M4 Max スパイクで最速かつ安定を確認）
                let config = MLModelConfiguration()
                config.computeUnits = .cpuAndGPU
                let model: MLModel
                do {
                    model = try MLModel(contentsOf: bundleURL, configuration: config)
                } catch {
                    throw CodecFailure.mismatch("BiRefNet モデルを読み込めません: \(error.localizedDescription)")
                }

                let inputProvider = try MLDictionaryFeatureProvider(dictionary: [
                    "image": MLFeatureValue(multiArray: imageArray),
                ])
                let output = try model.prediction(from: inputProvider)
                guard let logitsArr = output.featureValue(for: "logits")?.multiArrayValue else {
                    throw CodecFailure.failed("BiRefNet の出力 feature（logits）が見つかりません")
                }
                return try birefnetExtractLogitsMask(from: logitsArr, size: birefnetSize)
            }

            guard solidCount > 0 else {
                status.pointee = kuraOK
                outFound.pointee = 0
                return nil
            }
            guard let mw = UInt32(exactly: birefnetSize),
                  let mh = UInt32(exactly: birefnetSize)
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
            writeError("Core ML BiRefNet 推論に失敗しました: \(error.localizedDescription)", err, errCap)
            return nil
        }
    }
}
