// Vision の VNDetectHorizonRequest で 8bit 不透明 RGBX8 画像の水平線補正角を検出する（M19 段 7）。
//
// 書き方の規則（Bridge.swift と同じ）：
// `!`・`try!`・`as!` を使わず、ポインタ・長さ・掛け算あふれをすべて検証してから呼ぶ。
import CoreGraphics
import Foundation
import KuraMacC
import Vision

private let maxHorizonDim: Int = 16_384
private let minHorizonDim: Int = 8

/// 8bit 不透明 RGBX8 画素列から水平線の補正角（時計回り正のラジアン）と信頼度を検出する。
/// 水平線が見つからなければ `outFound = 0` で `KURA_OK` を返す。
@_cdecl("kura_detect_horizon")
public func kuraDetectHorizon(
    _ rgba: UnsafePointer<UInt8>?,
    _ len: Int64,
    _ width: Int64,
    _ height: Int64,
    _ rowBytes: Int64,
    _ outAngleRad: UnsafeMutablePointer<Double>?,
    _ outConfidence: UnsafeMutablePointer<Float>?,
    _ outFound: UnsafeMutablePointer<Int32>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    guard let outAngleRad, let outConfidence, let outFound else {
        writeError("出力先のポインタがありません", err, errCap)
        return kuraInvalid
    }
    outAngleRad.pointee = 0.0
    outConfidence.pointee = 0.0
    outFound.pointee = 0

    guard let rgba,
          let w = nonNegative(width),
          let h = nonNegative(height),
          let stride = nonNegative(rowBytes),
          let byteLen = nonNegative(len)
    else {
        writeError("画像の指定が不正です", err, errCap)
        return kuraInvalid
    }
    if w < minHorizonDim || h < minHorizonDim || w > maxHorizonDim || h > maxHorizonDim {
        writeError("水平検出の対象サイズが範囲外です", err, errCap)
        return kuraInvalid
    }
    guard let minRow = mulChecked(w, 4),
          stride >= minRow,
          let needed = mulChecked(stride, h),
          byteLen >= needed
    else {
        writeError("画素バッファの大きさが足りません", err, errCap)
        return kuraInvalid
    }

    guard let cfData = CFDataCreate(kCFAllocatorDefault, rgba, needed),
          let provider = CGDataProvider(data: cfData),
          let colorSpace = CGColorSpace(name: CGColorSpace.sRGB)
    else {
        writeError("CGImage の入力を作れません", err, errCap)
        return kuraFailed
    }
    let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue)
    guard let cgImage = CGImage(
        width: w,
        height: h,
        bitsPerComponent: 8,
        bitsPerPixel: 32,
        bytesPerRow: stride,
        space: colorSpace,
        bitmapInfo: bitmapInfo,
        provider: provider,
        decode: nil,
        shouldInterpolate: false,
        intent: .defaultIntent
    ) else {
        writeError("CGImage を作れません", err, errCap)
        return kuraFailed
    }

    let request = VNDetectHorizonRequest()
    let handler = VNImageRequestHandler(cgImage: cgImage, orientation: .up, options: [:])
    do {
        try handler.perform([request])
    } catch {
        writeError("Vision の水平検出に失敗しました: \(error.localizedDescription)", err, errCap)
        return kuraFailed
    }

    guard let obs = request.results?.first else {
        return kuraOK
    }
    // VNHorizonObservation.transform は下左原点（CCW 正）で水平に戻す回転アフィン。
    // 画面座標（上左原点、image.rotate は CW 正）への補正角は -atan2(b, a)（実機往復テストで検証）。
    let t = obs.transform
    let ccwRad = atan2(Double(t.b), Double(t.a))
    let cwRad = ccwRad == 0.0 ? 0.0 : -ccwRad
    if !cwRad.isFinite {
        return kuraOK
    }
    outAngleRad.pointee = cwRad
    outConfidence.pointee = obs.confidence
    outFound.pointee = 1
    return kuraOK
}
