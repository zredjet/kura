// Core ML LaMa512 による内容に応じた修復推論（M32b-2。docs/research/m32b-coreml-spike.md・ADR-288・ADR-289）。
//
// 書き方の規則（Bridge.swift・MlMask.swift・MlModels.swift と同じ）：
// - `!`・`try!`・`as!`・あふれ未検証算術・範囲未検証添字を一切使わない。
// - Core ML / Foundation の一時オブジェクトはすべて `autoreleasepool { ... }` 内で解放する。
// - `MLModelConfiguration.computeUnits` は **`.cpuAndGPU` 厳密固定**（`.cpuAndNeuralEngine` / `.all` 禁止：
//   実機スパイクで `.cpuAndNeuralEngine` がマゼンタ色の破損修復［L1 = 0.2100］を起こすことを確認済み）。
// - 出力テンソル `result` の全要素に対して `v.isFinite` 検証を必須とし、NaN / Inf が 1 つでもあれば
//   即座に `kuraFailed` を返す（破損画素を絶対に外へ出さない）。
import CoreML
import Darwin
import Foundation
import KuraMacC

private let lamaSize: Int = 512
private let lamaPlaneLen: Int = lamaSize * lamaSize
private let lamaRgbLen: Int = 3 * lamaPlaneLen
private let lamaBundleName: String = "LaMa512.mlmodelc"

/// LaMa512 が生成したストレート RGB `[0.0, 1.0]`（CHW `Float32`、`3 * 512 * 512` 要素）を保持する不透明ハンドル。
private final class MlLamaHandle {
    let floats: [Float]

    init(floats: [Float]) {
        self.floats = floats
    }
}

/// パス文字列の `lstat` でシンボリックリンクでない通常ディレクトリかを検証する。
private func isRealLamaDirectory(_ path: String) -> Bool {
    var st = stat()
    guard lstat(path, &st) == 0 else { return false }
    return (st.st_mode & S_IFMT) == S_IFDIR
}

/// IEEE 754 binary16（`UInt16` ビット表現）を厳密に `Float`（binary32）へ変換する。
/// 全アーキテクチャ共通で有限値・サブノーマル・Inf・NaN を忠実に再現する。
private func decodeFloat16Bits(_ bits: UInt16) -> Float {
    let sign = UInt32(bits >> 15) << 31
    let exp = Int((bits >> 10) & 0x1F)
    let frac = UInt32(bits & 0x03FF)
    if exp == 0 {
        if frac == 0 {
            return Float(bitPattern: sign)
        }
        // サブノーマル：正規化して binary32 指数へ移す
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
        // Inf または NaN（呼び出し元の `isFinite` で必ず弾かれる）
        let nanBits: UInt32 = frac == 0 ? 0 : (0x0040_0000 | (frac << 13))
        return Float(bitPattern: sign | (0xFF << 23) | nanBits)
    }
    let e32 = UInt32(exp + (127 - 15))
    return Float(bitPattern: sign | (e32 << 23) | (frac << 13))
}

/// 4 次元 `MLMultiArray` 形状のストライド（要素単位）を検証し、正かつ非重複かを返す。
private func validateNonOverlapping3DStrides(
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
    guard sc > 0, sy > 0, sx > 0 else { return nil }

    // 3 軸 `(len, stride)` を stride 昇順に並べ、各軸が前軸の占有範囲と重ならないことを検証
    var axes: [(len: Int, stride: Int)] = [
        (channels, sc),
        (height, sy),
        (width, sx),
    ]
    axes.sort { $0.stride < $1.stride }
    var required = 1
    for axis in axes {
        guard axis.stride >= required else { return nil }
        guard let next = mulChecked(axis.len, axis.stride) else { return nil }
        required = next
    }

    // 物理バッファ長（バイト数）に対して最大参照バイト終端が収まることを検証
    guard let maxC = mulChecked(channels - 1, sc),
          let maxY = mulChecked(height - 1, sy),
          let maxX = mulChecked(width - 1, sx),
          let maxCY = addChecked(maxC, maxY),
          let maxIdx = addChecked(maxCY, maxX),
          let elemSpan = addChecked(maxIdx, 1),
          let neededBytes = mulChecked(elemSpan, elemSize),
          neededBytes <= byteCount
    else {
        return nil
    }
    return (sc, sy, sx)
}

/// 出力 `MLMultiArray`（`[1, 3, 512, 512]`、`Float16` / `Float32` / `Double`）から
/// CHW `Float32` 配列を読み出し、全要素の `isFinite` 検証と `[0.0, 1.0]` クランプを行う。
/// スコープ付き `withUnsafeBytes` と `loadUnaligned` を用い、パディング付き stride でも安全に読み出す。
func extractValidatedChwResult(from array: MLMultiArray) throws -> [Float] {
    let shape = array.shape
    guard shape.count == 4,
          shape[0].intValue == 1,
          shape[1].intValue == 3,
          shape[2].intValue == lamaSize,
          shape[3].intValue == lamaSize
    else {
        throw CodecFailure.failed("LaMa512 の出力テンソル形状が想定（[1, 3, 512, 512]）と一致しません")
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
            throw CodecFailure.unsupported("未対応の LaMa512 出力データ型です（\(dataType.rawValue)）")
        }

        guard let (sc, sy, sx) = validateNonOverlapping3DStrides(
            channels: 3,
            height: lamaSize,
            width: lamaSize,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("LaMa512 の出力テンソルストライドまたはバッファ長が不正です")
        }

        var out = [Float](repeating: 0.0, count: lamaRgbLen)
        switch dataType {
        case .float16:
            var c = 0
            while c < 3 {
                let srcC = c * sc
                let dstC = c * lamaPlaneLen
                var y = 0
                while y < lamaSize {
                    let srcRow = srcC + y * sy
                    let dstRow = dstC + y * lamaSize
                    var x = 0
                    while x < lamaSize {
                        let bits = rawBuf.loadUnaligned(
                            fromByteOffset: (srcRow + x * sx) * elemSize,
                            as: UInt16.self
                        )
                        let v = decodeFloat16Bits(bits)
                        guard v.isFinite else {
                            throw CodecFailure.failed("LaMa512 の推論結果に無効な数値（NaN/Inf）が含まれています")
                        }
                        out[dstRow + x] = min(max(v, 0.0), 1.0)
                        x += 1
                    }
                    y += 1
                }
                c += 1
            }
        case .float32:
            var c = 0
            while c < 3 {
                let srcC = c * sc
                let dstC = c * lamaPlaneLen
                var y = 0
                while y < lamaSize {
                    let srcRow = srcC + y * sy
                    let dstRow = dstC + y * lamaSize
                    var x = 0
                    while x < lamaSize {
                        let v = rawBuf.loadUnaligned(
                            fromByteOffset: (srcRow + x * sx) * elemSize,
                            as: Float.self
                        )
                        guard v.isFinite else {
                            throw CodecFailure.failed("LaMa512 の推論結果に無効な数値（NaN/Inf）が含まれています")
                        }
                        out[dstRow + x] = min(max(v, 0.0), 1.0)
                        x += 1
                    }
                    y += 1
                }
                c += 1
            }
        case .double:
            var c = 0
            while c < 3 {
                let srcC = c * sc
                let dstC = c * lamaPlaneLen
                var y = 0
                while y < lamaSize {
                    let srcRow = srcC + y * sy
                    let dstRow = dstC + y * lamaSize
                    var x = 0
                    while x < lamaSize {
                        let vd = rawBuf.loadUnaligned(
                            fromByteOffset: (srcRow + x * sx) * elemSize,
                            as: Double.self
                        )
                        guard vd.isFinite else {
                            throw CodecFailure.failed("LaMa512 の推論結果に無効な数値（NaN/Inf）が含まれています")
                        }
                        let v = Float(vd)
                        guard v.isFinite else {
                            throw CodecFailure.failed("LaMa512 の推論結果に無効な数値（NaN/Inf）が含まれています")
                        }
                        out[dstRow + x] = min(max(v, 0.0), 1.0)
                        x += 1
                    }
                    y += 1
                }
                c += 1
            }
        default:
            throw CodecFailure.unsupported("未対応の LaMa512 出力データ型です（\(dataType.rawValue)）")
        }
        return out
    }
}

/// 入力配列（要素数検証済み）を `MLMultiArray` の実ストライドへスコープ付き API で安全に書き込む。
func fillInputArray(
    _ array: MLMultiArray,
    channels: Int,
    src: UnsafePointer<Float>,
    label: String
) throws {
    guard array.dataType == .float32 else {
        throw CodecFailure.failed("LaMa512 の入力 \(label) テンソル型が不正です")
    }
    let elemSize = MemoryLayout<Float>.size
    try array.withUnsafeMutableBytes { rawBuf, strides in
        guard let (sc, sy, sx) = validateNonOverlapping3DStrides(
            channels: channels,
            height: lamaSize,
            width: lamaSize,
            strides: strides,
            elemSize: elemSize,
            byteCount: rawBuf.count
        ) else {
            throw CodecFailure.failed("LaMa512 の入力 \(label) テンソルストライドまたはバッファ長が不正です")
        }
        var c = 0
        while c < channels {
            let srcC = c * lamaPlaneLen
            let dstC = c * sc
            var y = 0
            while y < lamaSize {
                let srcRow = srcC + y * lamaSize
                let dstRow = dstC + y * sy
                var x = 0
                while x < lamaSize {
                    let v = src[srcRow + x]
                    guard v.isFinite else {
                        throw CodecFailure.invalid("LaMa512 の入力 \(label) に無効な数値（NaN/Inf）が含まれています")
                    }
                    rawBuf.storeBytes(
                        of: min(max(v, 0.0), 1.0),
                        toByteOffset: (dstRow + x * sx) * elemSize,
                        as: Float.self
                    )
                    x += 1
                }
                y += 1
            }
            c += 1
        }
    }
}

/// Core ML `LaMa512.mlmodelc`（`.cpuAndGPU` 厳密固定）で 512×512 修復推論を実行し、
/// CHW `Float32` ストレート RGB `[0.0, 1.0]`（`3 * 512 * 512` 要素）のハンドルを返す。
@_cdecl("kura_ml_lama_run")
public func kuraMlLamaRun(
    _ modelDirPtr: UnsafePointer<CChar>?,
    _ imageChw: UnsafePointer<Float>?,
    _ imageLen: Int64,
    _ maskChw: UnsafePointer<Float>?,
    _ maskLen: Int64,
    _ status: UnsafeMutablePointer<Int32>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> UnsafeMutableRawPointer? {
    autoreleasepool {
        guard let status else {
            writeError("出力状態ポインタがありません", err, errCap)
            return nil
        }
        status.pointee = kuraInvalid

        guard let modelDirPtr, let imageChw, let maskChw else {
            writeError("LaMa512 推論の引数が空です", err, errCap)
            return nil
        }
        guard imageLen == Int64(lamaRgbLen), maskLen == Int64(lamaPlaneLen) else {
            writeError(
                "LaMa512 の入力要素数が一致しません（image=\(imageLen), mask=\(maskLen)）",
                err,
                errCap
            )
            return nil
        }

        let modelDir = String(cString: modelDirPtr)
        guard !modelDir.isEmpty, modelDir.hasPrefix("/"), isRealLamaDirectory(modelDir) else {
            status.pointee = kuraMismatch
            writeError("LaMa512 のモデルディレクトリが不正です", err, errCap)
            return nil
        }
        let bundleURL = URL(fileURLWithPath: modelDir, isDirectory: true)
            .appendingPathComponent(lamaBundleName, isDirectory: true)
        guard isRealLamaDirectory(bundleURL.path) else {
            status.pointee = kuraMismatch
            writeError("LaMa512.mlmodelc ディレクトリが見つからないか不正です", err, errCap)
            return nil
        }

        do {
            let resultFloats: [Float] = try autoreleasepool {
                let imageArray = try MLMultiArray(
                    shape: [1, 3, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
                    dataType: .float32
                )
                let maskArray = try MLMultiArray(
                    shape: [1, 1, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
                    dataType: .float32
                )
                try fillInputArray(imageArray, channels: 3, src: imageChw, label: "image")
                try fillInputArray(maskArray, channels: 1, src: maskChw, label: "mask")

                // 重要：`.cpuAndNeuralEngine` は ANE 上でマゼンタ色の破損修復を起こすため禁止し、`.cpuAndGPU` に厳密固定する。
                let config = MLModelConfiguration()
                config.computeUnits = .cpuAndGPU
                let model: MLModel
                do {
                    model = try MLModel(contentsOf: bundleURL, configuration: config)
                } catch {
                    // モデル欠落・破損の読込失敗は `kuraMismatch` で構造化し、Rust 側で `ModelUnavailable { corrupt: true }` へ写像する
                    throw CodecFailure.mismatch("Core ML LaMa512 モデルを読み込めません: \(error.localizedDescription)")
                }
                let provider = try MLDictionaryFeatureProvider(dictionary: [
                    "image": MLFeatureValue(multiArray: imageArray),
                    "mask": MLFeatureValue(multiArray: maskArray),
                ])
                let output = try model.prediction(from: provider)
                guard let resultArray = output.featureValue(for: "result")?.multiArrayValue else {
                    throw CodecFailure.failed("LaMa512 の出力 feature \"result\" が見つかりません")
                }
                return try extractValidatedChwResult(from: resultArray)
            }

            let handle = MlLamaHandle(floats: resultFloats)
            handleOpened()
            status.pointee = kuraOK
            return Unmanaged.passRetained(handle).toOpaque()
        } catch let failure as CodecFailure {
            status.pointee = failure.status
            writeError(failure.message, err, errCap)
            return nil
        } catch {
            status.pointee = kuraFailed
            writeError("Core ML LaMa512 の推論に失敗しました: \(error.localizedDescription)", err, errCap)
            return nil
        }
    }
}

/// 生成済み LaMa512 結果ハンドルから `len` 要素（`3 * 512 * 512` ちょうど）を `buf` へコピーする。
@_cdecl("kura_ml_lama_copy")
public func kuraMlLamaCopy(
    _ handle: UnsafeMutableRawPointer?,
    _ buf: UnsafeMutablePointer<Float>?,
    _ len: Int64,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    autoreleasepool {
        guard let handle, let buf, let elemLen = nonNegative(len) else {
            writeError("LaMa512 結果受け取り引数が不正です", err, errCap)
            return kuraInvalid
        }
        let obj = Unmanaged<MlLamaHandle>.fromOpaque(handle).takeUnretainedValue()
        guard elemLen == obj.floats.count else {
            writeError(
                "LaMa512 結果バッファ長が一致しません（期待 \(obj.floats.count)、指定 \(elemLen)）",
                err,
                errCap
            )
            return kuraInvalid
        }
        obj.floats.withUnsafeBufferPointer { src in
            if let base = src.baseAddress, elemLen > 0 {
                buf.update(from: base, count: elemLen)
            }
        }
        return kuraOK
    }
}

/// LaMa512 結果ハンドルを解放する（1 回のみ呼ぶ）。
@_cdecl("kura_ml_lama_close")
public func kuraMlLamaClose(_ handle: UnsafeMutableRawPointer?) {
    autoreleasepool {
        guard let handle else { return }
        _ = Unmanaged<MlLamaHandle>.fromOpaque(handle).takeRetainedValue()
        handleClosed()
    }
}
