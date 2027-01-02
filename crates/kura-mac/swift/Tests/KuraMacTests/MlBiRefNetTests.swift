// Swift ヘルパー単体テスト（`SPEC-DEV-006`・ADR-297）。
import CoreML
import Foundation
import XCTest
@testable import KuraMac

final class MlBiRefNetTests: XCTestCase {
    func testRgbaLayoutValidationAcceptsTightFinalRowAndRejectsShortBuffer() {
        // 正常: 行幅に余白あり、最終行はタイト（width * 4 のみ）
        XCTAssertTrue(birefnetValidateRgbaLayout(width: 4, height: 3, rowBytes: 32, byteCount: 2 * 32 + 16))
        // 拒否: 最終行が 1 バイト不足
        XCTAssertFalse(birefnetValidateRgbaLayout(width: 4, height: 3, rowBytes: 32, byteCount: 2 * 32 + 15))
        // 拒否: rowBytes < width * 4
        XCTAssertFalse(birefnetValidateRgbaLayout(width: 4, height: 3, rowBytes: 12, byteCount: 100))
        // 拒否: 0 寸法・上限超過
        XCTAssertFalse(birefnetValidateRgbaLayout(width: 0, height: 3, rowBytes: 16, byteCount: 100))
        XCTAssertFalse(birefnetValidateRgbaLayout(width: 16_385, height: 1, rowBytes: 16_385 * 4, byteCount: 16_385 * 4))
    }

    func testStrideValidationHandlesSingletonChannelAndRejectsOverlap() {
        // 正常: 単一チャネル (channels == 1) で sc == 0 かつパディング付き行ストライド、タイト最終行
        XCTAssertNotNil(
            birefnetValidateNonOverlapping3DStrides(
                channels: 1,
                height: 4,
                width: 4,
                strides: [0, 0, 8, 1],
                elemSize: 4,
                byteCount: (3 * 8 + 4) * 4
            )
        )
        // 正常: 3 チャネルパディング付き
        XCTAssertNotNil(
            birefnetValidateNonOverlapping3DStrides(
                channels: 3,
                height: 4,
                width: 4,
                strides: [3 * 4 * 8, 4 * 8, 8, 1],
                elemSize: 4,
                byteCount: 3 * 4 * 8 * 4
            )
        )
        // 拒否: 重複ストライド
        XCTAssertNil(
            birefnetValidateNonOverlapping3DStrides(
                channels: 1,
                height: 4,
                width: 4,
                strides: [0, 0, 2, 1],
                elemSize: 4,
                byteCount: 64
            )
        )
        // 拒否: バッファ不足
        XCTAssertNil(
            birefnetValidateNonOverlapping3DStrides(
                channels: 1,
                height: 4,
                width: 4,
                strides: [0, 0, 8, 1],
                elemSize: 4,
                byteCount: (3 * 8 + 4) * 4 - 1
            )
        )
    }

    func testImageNetNormalizationAndTransparentZeroing() throws {
        // 2x2 ストレート RGBA8（余白あり stride = 16、最終行タイト = 8 => 24 B）
        // (0,0): R=255,G=0,B=0,A=255   (1,0): R=255,G=255,B=255,A=0（完全透明 → [0,0,0]）
        // (0,1): R=0,G=255,B=0,A=128   (1,1): R=0,G=0,B=255,A=255（ストレート RGB そのまま）
        let pixels: [UInt8] = [
            255, 0, 0, 255,   255, 255, 255, 0,   9, 9, 9, 9,   9, 9, 9, 9,
            0, 255, 0, 128,   0, 0, 255, 255,
        ]
        let chw: [Float] = try pixels.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else {
                XCTFail("baseAddress missing")
                return []
            }
            return try birefnetResizeNormalizeToChw(
                rgba: base,
                byteCount: raw.count,
                width: 2,
                height: 2,
                rowBytes: 16,
                targetSize: 2
            )
        }
        XCTAssertEqual(chw.count, 3 * 4)
        // (0,0): pure red
        XCTAssertEqual(chw[0], Float((1.0 - 0.485) / 0.229), accuracy: 1e-5)
        XCTAssertEqual(chw[4], Float((0.0 - 0.456) / 0.224), accuracy: 1e-5)
        XCTAssertEqual(chw[8], Float((0.0 - 0.406) / 0.225), accuracy: 1e-5)
        // (1,0): transparent -> [0, 0, 0]
        XCTAssertEqual(chw[1], Float((0.0 - 0.485) / 0.229), accuracy: 1e-5)
        XCTAssertEqual(chw[5], Float((0.0 - 0.456) / 0.224), accuracy: 1e-5)
        XCTAssertEqual(chw[9], Float((0.0 - 0.406) / 0.225), accuracy: 1e-5)
        // (0,1): straight green with A=128 (NOT premultiplied)
        XCTAssertEqual(chw[2], Float((0.0 - 0.485) / 0.229), accuracy: 1e-5)
        XCTAssertEqual(chw[6], Float((1.0 - 0.456) / 0.224), accuracy: 1e-5)
        XCTAssertEqual(chw[10], Float((0.0 - 0.406) / 0.225), accuracy: 1e-5)
        // (1,1): pure blue
        XCTAssertEqual(chw[3], Float((0.0 - 0.485) / 0.229), accuracy: 1e-5)
        XCTAssertEqual(chw[7], Float((0.0 - 0.456) / 0.224), accuracy: 1e-5)
        XCTAssertEqual(chw[11], Float((1.0 - 0.406) / 0.225), accuracy: 1e-5)
    }

    func testBoxDownscaleAndBilinearUpscale() throws {
        // Box downscale: 4x4 市松模様（0 と 255 の平均 → 127.5/255 = 0.5）→ 2x2
        var src4 = [UInt8](repeating: 255, count: 4 * 4 * 4)
        for y in 0..<4 {
            for x in 0..<4 {
                let v: UInt8 = ((x + y) % 2 == 0) ? 255 : 0
                let o = (y * 4 + x) * 4
                src4[o] = v
                src4[o + 1] = v
                src4[o + 2] = v
                src4[o + 3] = 255
            }
        }
        let down: [Float] = try src4.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else {
                throw CodecFailure.failed("baseAddress missing")
            }
            return try birefnetResizeNormalizeToChw(
                rgba: base,
                byteCount: raw.count,
                width: 4,
                height: 4,
                rowBytes: 16,
                targetSize: 2
            )
        }
        for i in 0..<4 {
            XCTAssertEqual(down[i], Float((0.5 - 0.485) / 0.229), accuracy: 1e-4)
        }

        // Bilinear upscale: 2x1 [0, 255] → 4x1（中央は滑らかな中間値）
        let src2: [UInt8] = [0, 0, 0, 255, 255, 255, 255, 255]
        let up: [Float] = try src2.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else {
                throw CodecFailure.failed("baseAddress missing")
            }
            return try birefnetResizeNormalizeToChw(
                rgba: base,
                byteCount: raw.count,
                width: 2,
                height: 1,
                rowBytes: 8,
                targetSize: 4
            )
        }
        let expectedR: [Double] = [0.0, 0.25, 0.75, 1.0]
        for x in 0..<4 {
            XCTAssertEqual(up[x], Float((expectedR[x] - 0.485) / 0.229), accuracy: 1e-4)
        }
    }

    func testLogitsMaskPreservesSoftAlphaZeroesLowNoiseAndHandlesEmptyAndNonFinite() throws {
        // Float32 [1, 1, 2, 2]:
        //   (0,0): -6.0  -> sigmoid ~0.00247 -> rawQ 1 -> clamped 0
        //   (1,0): -1.0  -> sigmoid ~0.2689  -> rawQ 69 (preserved soft hair edge!)
        //   (0,1):  0.0  -> sigmoid 0.5      -> rawQ 128 (NOT counted as solid because logit > 0 required)
        //   (1,1):  5.0  -> sigmoid ~0.9933  -> rawQ 253 (solid!)
        let arr = try MLMultiArray(shape: [1, 1, 2, 2], dataType: .float32)
        let values: [Float] = [-6.0, -1.0, 0.0, 5.0]
        arr.withUnsafeMutableBytes { rawBuf, strides in
            let sy = strides[2]
            let sx = strides[3]
            for y in 0..<2 {
                for x in 0..<2 {
                    var v = values[y * 2 + x]
                    let off = (y * sy + x * sx) * MemoryLayout<Float>.size
                    withUnsafeBytes(of: &v) { b in
                        rawBuf[off..<(off + 4)].copyBytes(from: b)
                    }
                }
            }
        }
        let (mask, solid) = try birefnetExtractLogitsMask(from: arr, size: 2)
        XCTAssertEqual(mask[0], 0)
        XCTAssertEqual(mask[1], 69)
        XCTAssertEqual(mask[2], 128)
        XCTAssertEqual(mask[3], 253)
        XCTAssertEqual(solid, 1)

        // All-negative / zero logits => solid == 0 (Empty!)
        let emptyArr = try MLMultiArray(shape: [1, 1, 2, 2], dataType: .float32)
        let emptyVals: [Float] = [-10.0, -2.0, -0.5, 0.0]
        emptyArr.withUnsafeMutableBytes { rawBuf, strides in
            let sy = strides[2]
            let sx = strides[3]
            for y in 0..<2 {
                for x in 0..<2 {
                    var v = emptyVals[y * 2 + x]
                    let off = (y * sy + x * sx) * MemoryLayout<Float>.size
                    withUnsafeBytes(of: &v) { b in
                        rawBuf[off..<(off + 4)].copyBytes(from: b)
                    }
                }
            }
        }
        let (_, emptySolid) = try birefnetExtractLogitsMask(from: emptyArr, size: 2)
        XCTAssertEqual(emptySolid, 0)

        // Non-finite Float32 (NaN) => rejected
        let nanArr = try MLMultiArray(shape: [1, 1, 2, 2], dataType: .float32)
        nanArr.withUnsafeMutableBytes { rawBuf, strides in
            var nanVal: Float = .nan
            withUnsafeBytes(of: &nanVal) { b in
                rawBuf[0..<4].copyBytes(from: b)
            }
        }
        XCTAssertThrowsError(try birefnetExtractLogitsMask(from: nanArr, size: 2))

        // Float16 + padded stride + singleton sc == 0
        let f16Arr = try MLMultiArray(
            dataPointer: UnsafeMutableRawPointer.allocate(byteCount: 2 * 4 * 2, alignment: 2),
            shape: [1, 1, 2, 2],
            dataType: .float16,
            strides: [0, 0, 4, 1],
            deallocator: { ptr in ptr.deallocate() }
        )
        let f16Vals: [Float] = [-8.0, 0.5, -1.0, 4.0]
        f16Arr.withUnsafeMutableBytes { rawBuf, strides in
            let sy = strides[2]
            let sx = strides[3]
            for y in 0..<2 {
                for x in 0..<2 {
                    var bits = sam2EncodeFloatToFloat16Bits(f16Vals[y * 2 + x]) ?? 0
                    let off = (y * sy + x * sx) * 2
                    withUnsafeBytes(of: &bits) { b in
                        rawBuf[off..<(off + 2)].copyBytes(from: b)
                    }
                }
            }
        }
        let (f16Mask, f16Solid) = try birefnetExtractLogitsMask(from: f16Arr, size: 2)
        XCTAssertEqual(f16Mask[0], 0)
        XCTAssertTrue(f16Mask[1] > 128 && f16Mask[1] < 200)
        XCTAssertTrue(f16Mask[2] >= 3 && f16Mask[2] < 128)
        XCTAssertTrue(f16Mask[3] >= 250)
        XCTAssertEqual(f16Solid, 2)
    }

    func testFillImageTensorWritesLogicalElements() throws {
        let chw = (0..<(3 * 2 * 2)).map { Float($0) * 0.25 }
        let arr = try MLMultiArray(shape: [1, 3, 2, 2], dataType: .float32)
        try birefnetFillImageTensor(into: arr, chw: chw, size: 2)
        arr.withUnsafeBytes { rawBuf in
            let sc = arr.strides[1].intValue
            let sy = arr.strides[2].intValue
            let sx = arr.strides[3].intValue
            for c in 0..<3 {
                for y in 0..<2 {
                    for x in 0..<2 {
                        let off = (c * sc + y * sy + x * sx) * 4
                        let got = rawBuf.loadUnaligned(fromByteOffset: off, as: Float.self)
                        XCTAssertEqual(got, chw[c * 4 + y * 2 + x], accuracy: 1e-6)
                    }
                }
            }
        }

        var bad = chw
        bad[0] = .infinity
        XCTAssertThrowsError(try birefnetFillImageTensor(into: arr, chw: bad, size: 2))
    }

    func testDoubleLogitsAndNilOutPointerInitializesStatus() throws {
        // Float64 / double [1, 1, 2, 2]
        let dblArr = try MLMultiArray(shape: [1, 1, 2, 2], dataType: .double)
        let dblVals: [Double] = [-9.0, -0.5, 0.0, 6.0]
        dblArr.withUnsafeMutableBytes { rawBuf, strides in
            let sy = strides[2]
            let sx = strides[3]
            for y in 0..<2 {
                for x in 0..<2 {
                    var v = dblVals[y * 2 + x]
                    let off = (y * sy + x * sx) * MemoryLayout<Double>.size
                    withUnsafeBytes(of: &v) { b in
                        rawBuf[off..<(off + MemoryLayout<Double>.size)].copyBytes(from: b)
                    }
                }
            }
        }
        let (dblMask, dblSolid) = try birefnetExtractLogitsMask(from: dblArr, size: 2)
        XCTAssertEqual(dblMask[0], 0)
        XCTAssertTrue(dblMask[1] >= 3 && dblMask[1] < 128)
        XCTAssertEqual(dblMask[2], 128)
        XCTAssertTrue(dblMask[3] >= 254)
        XCTAssertEqual(dblSolid, 1)

        // Non-finite Float64 => rejected
        let nanDbl = try MLMultiArray(shape: [1, 1, 2, 2], dataType: .double)
        nanDbl.withUnsafeMutableBytes { rawBuf, _ in
            var v: Double = .nan
            withUnsafeBytes(of: &v) { b in
                rawBuf[0..<MemoryLayout<Double>.size].copyBytes(from: b)
            }
        }
        XCTAssertThrowsError(try birefnetExtractLogitsMask(from: nanDbl, size: 2))

        // nil outW with non-nil status => status must be initialized to kuraInvalid
        var status: Int32 = 0
        var outH: UInt32 = 99
        var outFound: Int32 = 99
        let res = kuraMlBirefnetRun(nil, nil, 0, 0, 0, 0, nil, &outH, &outFound, &status, nil, 0)
        XCTAssertNil(res)
        XCTAssertEqual(status, kuraInvalid)
    }
}
