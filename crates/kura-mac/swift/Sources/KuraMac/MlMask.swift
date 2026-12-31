// Apple Vision による前景被写体・人物マスク生成（M26 段 2。docs/editing.md §26.1・ADR-272）。
//
// 書き方の規則（Bridge.swift・Horizon.swift と同じ）：
// - `!`・`try!`・`as!`・あふれ未検証算術・範囲未検証添字を一切使わない。
// - Vision / CoreGraphics / CoreVideo の一時オブジェクトはすべて `autoreleasepool { ... }` 内で解放する。
// - 浮動小数マスク量子化は必ず `v.isFinite` を検証し、NaN / Inf は 0 へ落とす。
// - 入力 `CGImage` は乗算済み `Rgba8`（`premultipliedLast`）＋指定色空間（sRGB / Display P3）で組む。
import CoreGraphics
import CoreVideo
import Foundation
import KuraMacC
import Vision

private let mlMaxDim: Int = 16_384
private let mlMaxPixels: Int = 64_000_000
private let mlKindForeground: Int32 = 1
private let mlKindPerson: Int32 = 2
private let mlColorSpaceDisplayP3: Int32 = 1

/// Vision・Core ML が生成した `Gray8` マスク（`CVPixelBuffer` 等はすでに解放済み）を Rust へ受け渡す不透明ハンドル。
internal final class MlMaskHandle {
    let bytes: [UInt8]

    init(bytes: [UInt8]) {
        self.bytes = bytes
    }
}

/// `CVPixelBuffer`（`OneComponent32Float` または `OneComponent8`）から行詰め `Gray8` バイト列と
/// `(width, height, nonZeroCount, maxVal)` を安全に取り出す。
private func extractGray8(from pixelBuffer: CVPixelBuffer) throws -> ([UInt8], Int, Int, Int, UInt8) {
    let lockStatus = CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    guard lockStatus == kCVReturnSuccess else {
        throw CodecFailure.failed("マスク PixelBuffer をロックできません（\(lockStatus)）")
    }
    defer {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly)
    }

    let pw = CVPixelBufferGetWidth(pixelBuffer)
    let ph = CVPixelBufferGetHeight(pixelBuffer)
    guard pw > 0, ph > 0, pw <= mlMaxDim, ph <= mlMaxDim,
          let total = mulChecked(pw, ph), total <= mlMaxPixels
    else {
        throw CodecFailure.failed("Vision が返したマスク寸法（\(pw)×\(ph)）が範囲外です")
    }

    let bpr = CVPixelBufferGetBytesPerRow(pixelBuffer)
    guard !CVPixelBufferIsPlanar(pixelBuffer),
          let _ = mulChecked(ph, bpr),
          let base = CVPixelBufferGetBaseAddress(pixelBuffer)
    else {
        throw CodecFailure.failed("マスク PixelBuffer のレイアウトまたはアドレスが不正です")
    }

    let pixFmt = CVPixelBufferGetPixelFormatType(pixelBuffer)
    var out = [UInt8](repeating: 0, count: total)
    var nonZero = 0
    var maxVal: UInt8 = 0

    if pixFmt == kCVPixelFormatType_OneComponent32Float {
        guard let minRow = mulChecked(pw, 4), bpr >= minRow else {
            throw CodecFailure.failed("Float32 マスクの行幅が不足しています")
        }
        out.withUnsafeMutableBufferPointer { dst in
            guard let dstBase = dst.baseAddress else { return }
            var y = 0
            while y < ph {
                let rowOffset = y * bpr
                let dstRow = y * pw
                var x = 0
                while x < pw {
                    let v = base.advanced(by: rowOffset + x * 4).loadUnaligned(as: Float.self)
                    let q: UInt8
                    if v.isFinite {
                        let clamped = min(max(v, 0.0), 1.0)
                        q = UInt8(clamping: Int((clamped * 255.0).rounded()))
                    } else {
                        q = 0
                    }
                    dstBase[dstRow + x] = q
                    if q != 0 {
                        nonZero += 1
                        if q > maxVal { maxVal = q }
                    }
                    x += 1
                }
                y += 1
            }
        }
    } else if pixFmt == kCVPixelFormatType_OneComponent8 {
        guard bpr >= pw else {
            throw CodecFailure.failed("Gray8 マスクの行幅が不足しています")
        }
        out.withUnsafeMutableBufferPointer { dst in
            guard let dstBase = dst.baseAddress else { return }
            var y = 0
            while y < ph {
                let srcRow = base.advanced(by: y * bpr).assumingMemoryBound(to: UInt8.self)
                let dstRow = y * pw
                var x = 0
                while x < pw {
                    let q = srcRow[x]
                    dstBase[dstRow + x] = q
                    if q != 0 {
                        nonZero += 1
                        if q > maxVal { maxVal = q }
                    }
                    x += 1
                }
                y += 1
            }
        }
    } else {
        throw CodecFailure.unsupported("未対応の Vision マスク画素形式です（\(fourCC(pixFmt))）")
    }

    return (out, pw, ph, nonZero, maxVal)
}

/// 乗算済み `Rgba8` 画素列から Apple Vision で前景被写体（`kind = 1`）または人物（`kind = 2`）の
/// `Gray8` マスクを生成し、非空時のみハンドルを返す。
/// 未検出または全画素 0 のときは `outFound = 0`・`status = KURA_OK` で `NULL` を返す（ハンドル未確保）。
@_cdecl("kura_ml_mask_run")
public func kuraMlMaskRun(
    _ kind: Int32,
    _ colorSpaceCode: Int32,
    _ rgba: UnsafePointer<UInt8>?,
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
        guard let outW, let outH, let outFound, let status else {
            writeError("出力先のポインタがありません", err, errCap)
            return nil
        }
        outW.pointee = 0
        outH.pointee = 0
        outFound.pointee = 0
        status.pointee = kuraInvalid

        guard kind == mlKindForeground || kind == mlKindPerson else {
            writeError("未知の ML マスク種別です（\(kind)）", err, errCap)
            return nil
        }
        guard colorSpaceCode == 0 || colorSpaceCode == mlColorSpaceDisplayP3 else {
            writeError("未知の色空間指定です（\(colorSpaceCode)）", err, errCap)
            return nil
        }
        guard let rgba,
              let w = nonNegative(width),
              let h = nonNegative(height),
              let stride = nonNegative(rowBytes),
              let byteLen = nonNegative(len)
        else {
            writeError("画像の指定が不正です", err, errCap)
            return nil
        }
        guard w >= 1, h >= 1, w <= mlMaxDim, h <= mlMaxDim,
              let pixels = mulChecked(w, h), pixels <= mlMaxPixels
        else {
            writeError("ML 対象の画像寸法（\(w)×\(h)）が上限外です", err, errCap)
            return nil
        }
        guard let minRow = mulChecked(w, 4),
              stride >= minRow,
              let needed = mulChecked(stride, h),
              byteLen >= needed
        else {
            writeError("画素バッファの大きさが足りません", err, errCap)
            return nil
        }

        let csName = colorSpaceCode == mlColorSpaceDisplayP3
            ? CGColorSpace.displayP3
            : CGColorSpace.sRGB
        guard let cfData = CFDataCreate(kCFAllocatorDefault, rgba, needed),
              let provider = CGDataProvider(data: cfData),
              let cgColorSpace = CGColorSpace(name: csName)
        else {
            status.pointee = kuraFailed
            writeError("CGImage の入力を作れません", err, errCap)
            return nil
        }
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        guard let cgImage = CGImage(
            width: w,
            height: h,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: stride,
            space: cgColorSpace,
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: false,
            intent: .defaultIntent
        ) else {
            status.pointee = kuraFailed
            writeError("CGImage を作れません", err, errCap)
            return nil
        }

        do {
            let extracted: ([UInt8], Int, Int, Int, UInt8)? = try autoreleasepool {
                let handler = VNImageRequestHandler(cgImage: cgImage, orientation: .up, options: [:])
                if kind == mlKindForeground {
                    let request = VNGenerateForegroundInstanceMaskRequest()
                    try handler.perform([request])
                    guard let obs = request.results?.first else {
                        return nil
                    }
                    let instances = obs.allInstances
                    if instances.isEmpty {
                        return nil
                    }
                    let pb = try obs.generateScaledMaskForImage(forInstances: instances, from: handler)
                    return try extractGray8(from: pb)
                } else {
                    let request = VNGeneratePersonSegmentationRequest()
                    request.qualityLevel = .accurate
                    request.outputPixelFormat = kCVPixelFormatType_OneComponent8
                    try handler.perform([request])
                    guard let obs = request.results?.first else {
                        return nil
                    }
                    return try extractGray8(from: obs.pixelBuffer)
                }
            }

            // 人物セグメンテーションは人物不在画像でも辺縁に 1..4 程度の微小シグモイド雑音を返すため、
            // 最大信頼度が 128（50%）未満なら未検出として扱い、検出時は 0..255 の軟境界アルファをそのまま保持する。
            guard let (bytes, pw, ph, nonZero, maxVal) = extracted,
                  nonZero > 0,
                  kind != mlKindPerson || maxVal >= 128
            else {
                status.pointee = kuraOK
                outFound.pointee = 0
                return nil
            }
            guard let pwU32 = UInt32(exactly: pw), let phU32 = UInt32(exactly: ph) else {
                status.pointee = kuraFailed
                writeError("出力マスク寸法を 32 ビット整数に変換できません", err, errCap)
                return nil
            }
            let handle = MlMaskHandle(bytes: bytes)
            handleOpened()
            outW.pointee = pwU32
            outH.pointee = phU32
            outFound.pointee = 1
            status.pointee = kuraOK
            return Unmanaged.passRetained(handle).toOpaque()
        } catch let failure as CodecFailure {
            status.pointee = failure.status
            writeError(failure.message, err, errCap)
            return nil
        } catch {
            status.pointee = kuraFailed
            writeError("Apple Vision のマスク生成に失敗しました: \(error.localizedDescription)", err, errCap)
            return nil
        }
    }
}

/// 生成済み ML マスクハンドルから `len` バイト（`out_w * out_h` ちょうど）を `buf` へコピーする。
@_cdecl("kura_ml_mask_copy")
public func kuraMlMaskCopy(
    _ handle: UnsafeMutableRawPointer?,
    _ buf: UnsafeMutablePointer<UInt8>?,
    _ len: Int64,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    autoreleasepool {
        guard let handle, let buf, let byteLen = nonNegative(len) else {
            writeError("マスク受け取り引数が不正です", err, errCap)
            return kuraInvalid
        }
        let obj = Unmanaged<MlMaskHandle>.fromOpaque(handle).takeUnretainedValue()
        guard byteLen == obj.bytes.count else {
            writeError("マスク受け取りバッファ長が一致しません（期待 \(obj.bytes.count)、指定 \(byteLen)）", err, errCap)
            return kuraInvalid
        }
        obj.bytes.withUnsafeBytes { raw in
            if let src = raw.baseAddress, byteLen > 0 {
                buf.update(from: src.assumingMemoryBound(to: UInt8.self), count: byteLen)
            }
        }
        return kuraOK
    }
}

/// ML マスクハンドルを解放する（1 回のみ呼ぶ）。
@_cdecl("kura_ml_mask_close")
public func kuraMlMaskClose(_ handle: UnsafeMutableRawPointer?) {
    autoreleasepool {
        guard let handle else { return }
        _ = Unmanaged<MlMaskHandle>.fromOpaque(handle).takeRetainedValue()
        handleClosed()
    }
}

/// 実行環境の OS 版（例 `"macOS 26.2.0"`）と計算装置表記（`"Apple Vision"`）を UTF-8 NUL 終端で書く。
@_cdecl("kura_ml_env_info")
public func kuraMlEnvInfo(
    _ osBuf: UnsafeMutablePointer<UInt8>?,
    _ osCap: Int64,
    _ devBuf: UnsafeMutablePointer<UInt8>?,
    _ devCap: Int64
) -> Int32 {
    autoreleasepool {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        let osStr = "macOS \(v.majorVersion).\(v.minorVersion).\(v.patchVersion)"
        writeError(osStr, osBuf, osCap)
        writeError("Apple Vision", devBuf, devCap)
        return kuraOK
    }
}
