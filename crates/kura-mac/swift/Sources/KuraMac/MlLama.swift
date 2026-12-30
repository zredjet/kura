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

/// 4 次元 `MLMultiArray` 形状のストライド（要素単位）を安全に取り出す。
private func extract4DStrides(_ array: MLMultiArray) -> (Int, Int, Int, Int)? {
    let shape = array.shape
    let strides = array.strides
    guard shape.count == 4, strides.count == 4 else { return nil }
    let s0 = strides[0].intValue
    let s1 = strides[1].intValue
    let s2 = strides[2].intValue
    let s3 = strides[3].intValue
    guard s0 >= 0, s1 >= 0, s2 >= 0, s3 >= 0 else { return nil }
    return (s0, s1, s2, s3)
}

/// 出力 `MLMultiArray`（`[1, 3, 512, 512]`、`Float16` / `Float32` / `Double`）から
/// CHW `Float32` 配列を読み出し、全要素の `isFinite` 検証と `[0.0, 1.0]` クランプを行う。
private func extractValidatedChwResult(from array: MLMultiArray) throws -> [Float] {
    let shape = array.shape
    guard shape.count == 4,
          shape[0].intValue == 1,
          shape[1].intValue == 3,
          shape[2].intValue == lamaSize,
          shape[3].intValue == lamaSize,
          let (_, sc, sy, sx) = extract4DStrides(array)
    else {
        throw CodecFailure.failed("LaMa512 の出力テンソル形状が想定（[1, 3, 512, 512]）と一致しません")
    }

    // 最大参照インデックスが要素数内に収まることを事前検証
    guard let maxC = mulChecked(2, sc),
          let maxY = mulChecked(lamaSize - 1, sy),
          let maxX = mulChecked(lamaSize - 1, sx),
          let maxCY = addChecked(maxC, maxY),
          let maxIdx = addChecked(maxCY, maxX),
          maxIdx < array.count
    else {
        throw CodecFailure.failed("LaMa512 の出力テンソルストライドが不正です")
    }

    var out = [Float](repeating: 0.0, count: lamaRgbLen)
    let rawPtr = array.dataPointer
    let dataType = array.dataType

    switch dataType {
    case .float16:
        let typed = rawPtr.assumingMemoryBound(to: UInt16.self)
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
                    let v = decodeFloat16Bits(typed[srcRow + x * sx])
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
        let typed = rawPtr.assumingMemoryBound(to: Float.self)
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
                    let v = typed[srcRow + x * sx]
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
        let typed = rawPtr.assumingMemoryBound(to: Double.self)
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
                    let vd = typed[srcRow + x * sx]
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

/// 入力配列（要素数検証済み）を `MLMultiArray` のストライドへ安全に書き込む。
private func fillInputArray(
    _ array: MLMultiArray,
    channels: Int,
    src: UnsafePointer<Float>,
    label: String
) throws {
    guard array.dataType == .float32,
          let (_, sc, sy, sx) = extract4DStrides(array),
          let maxC = mulChecked(channels - 1, sc),
          let maxY = mulChecked(lamaSize - 1, sy),
          let maxX = mulChecked(lamaSize - 1, sx),
          let maxCY = addChecked(maxC, maxY),
          let maxIdx = addChecked(maxCY, maxX),
          maxIdx < array.count
    else {
        throw CodecFailure.failed("LaMa512 の入力 \(label) テンソルストライドが不正です")
    }
    let dst = array.dataPointer.assumingMemoryBound(to: Float.self)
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
                dst[dstRow + x * sx] = min(max(v, 0.0), 1.0)
                x += 1
            }
            y += 1
        }
        c += 1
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
            writeError("LaMa512 のモデルディレクトリが不正です", err, errCap)
            return nil
        }
        let bundleURL = URL(fileURLWithPath: modelDir, isDirectory: true)
            .appendingPathComponent(lamaBundleName, isDirectory: true)
        guard isRealLamaDirectory(bundleURL.path) else {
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
                let model = try MLModel(contentsOf: bundleURL, configuration: config)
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
