import CoreML
import Foundation
import XCTest
@testable import KuraMac

final class MlSam2Tests: XCTestCase {
    func testStrideValidationAcceptsPaddedAndRejectsOverlappingOrTruncated() {
        // 正常: パディングあり 4D ストライド
        XCTAssertTrue(
            sam2ValidateNonOverlappingStrides(
                shape: [1, 3, 256, 256],
                strides: [3 * 256 * 288, 256 * 288, 288, 1],
                elemSize: 2,
                byteCount: 3 * 256 * 288 * 2
            )
        )
        // 正常: 単一軸 (len == 1) の stride == 0 かつタイト最終行
        XCTAssertTrue(
            sam2ValidateNonOverlappingStrides(
                shape: [1, 1, 4, 4],
                strides: [0, 0, 8, 1],
                elemSize: 2,
                byteCount: (3 * 8 + 4) * 2
            )
        )
        // 拒否: 重複ストライド (sy < width)
        XCTAssertFalse(
            sam2ValidateNonOverlappingStrides(
                shape: [1, 3, 256, 256],
                strides: [3 * 128 * 256, 128 * 256, 128, 1],
                elemSize: 2,
                byteCount: 3 * 256 * 256 * 2
            )
        )
        // 拒否: 非単一軸で stride == 0
        XCTAssertFalse(
            sam2ValidateNonOverlappingStrides(
                shape: [1, 3],
                strides: [3, 0],
                elemSize: 2,
                byteCount: 64
            )
        )
        // 拒否: バッファ長不足
        XCTAssertFalse(
            sam2ValidateNonOverlappingStrides(
                shape: [1, 3, 256, 256],
                strides: [3 * 256 * 256, 256 * 256, 256, 1],
                elemSize: 2,
                byteCount: 3 * 256 * 256 * 2 - 2
            )
        )
    }

    func testFloat16EncodeDecodeRoundTripAndNonFiniteRejection() {
        let samples: [Float] = [0.0, -0.0, 0.5, 1.0, -2.5, 128.25, 1024.0, 65504.0, 0.000061035156]
        for s in samples {
            guard let bits = sam2EncodeFloatToFloat16Bits(s) else {
                XCTFail("expected finite Float16 bits for \(s)")
                continue
            }
            XCTAssertTrue(sam2IsFiniteFloat16Bits(bits))
            let back = sam2DecodeFloat16Bits(bits)
            XCTAssertEqual(back, s, accuracy: max(abs(s) * 0.001, 1e-4))
        }
        XCTAssertNil(sam2EncodeFloatToFloat16Bits(.nan))
        XCTAssertNil(sam2EncodeFloatToFloat16Bits(.infinity))
        XCTAssertNil(sam2EncodeFloatToFloat16Bits(-.infinity))
        XCTAssertNil(sam2EncodeFloatToFloat16Bits(70_000.0))
        XCTAssertFalse(sam2IsFiniteFloat16Bits(0x7C00)) // +Inf
        XCTAssertFalse(sam2IsFiniteFloat16Bits(0xFC00)) // -Inf
        XCTAssertFalse(sam2IsFiniteFloat16Bits(0x7E00)) // NaN
    }

    func testPointBoundsZeroAndFifteenAndNonFiniteRejected() throws {
        // 0 点は拒否
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [], ys: [], labels: [], srcW: 100, srcH: 100)
        )
        // 14 点は受理
        let xs14 = (0..<14).map { Float($0 * 5) }
        let ys14 = (0..<14).map { Float($0 * 4) }
        let lbl14 = (0..<14).map { Int32($0 % 2) }
        let (p14, l14) = try sam2BuildPromptInputs(xs: xs14, ys: ys14, labels: lbl14, srcW: 200, srcH: 100)
        XCTAssertEqual(p14.shape.map { $0.intValue }, [1, 14, 2])
        XCTAssertEqual(l14.shape.map { $0.intValue }, [1, 14])

        // 15 点は拒否（MaskDecoder sparse_embedding 上限 15 トークン = 14 点 + 1）
        let xs15 = (0..<15).map { Float($0 * 5) }
        let ys15 = (0..<15).map { Float($0 * 4) }
        let lbl15 = [Int32](repeating: 1, count: 15)
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: xs15, ys: ys15, labels: lbl15, srcW: 200, srcH: 100)
        )
        // NaN / Inf / 範囲外座標 / 不正ラベルは拒否
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [.nan], ys: [10], labels: [1], srcW: 100, srcH: 100)
        )
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [10], ys: [.infinity], labels: [1], srcW: 100, srcH: 100)
        )
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [-1], ys: [10], labels: [1], srcW: 100, srcH: 100)
        )
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [101], ys: [10], labels: [1], srcW: 100, srcH: 100)
        )
        XCTAssertThrowsError(
            try sam2BuildPromptInputs(xs: [10], ys: [10], labels: [2], srcW: 100, srcH: 100)
        )
    }

    func testArgmaxAndSigmoidAndNonFiniteOutputRejection() throws {
        // scores = [0.2, 0.95, 0.4] -> bestIdx = 1
        let scores = try MLMultiArray(shape: [1, 3], dataType: .float16)
        scores.withUnsafeMutableBytes { rawBuf, strides in
            let s1 = strides[1]
            let vals: [Float] = [0.2, 0.95, 0.4]
            for (i, v) in vals.enumerated() {
                var bits = (sam2EncodeFloatToFloat16Bits(v) ?? 0).littleEndian
                let off = i * s1 * 2
                withUnsafeBytes(of: &bits) { rawBuf[off..<(off + 2)].copyBytes(from: $0) }
            }
        }
        XCTAssertEqual(try sam2SelectBestMaskIndex(from: scores), 1)

        // scores に NaN が混ざると拒否
        let badScores = try MLMultiArray(shape: [1, 3], dataType: .float16)
        badScores.withUnsafeMutableBytes { rawBuf, strides in
            var nanBits: UInt16 = UInt16(0x7E00).littleEndian
            let off = strides[1] * 2
            withUnsafeBytes(of: &nanBits) { rawBuf[off..<(off + 2)].copyBytes(from: $0) }
        }
        XCTAssertThrowsError(try sam2SelectBestMaskIndex(from: badScores))

        // low_res_masks [1, 3, 256, 256]: bestIdx=1 の前半を +8.0 (sigmoid ~ 1.0 -> 255), 後半を -8.0 (sigmoid ~ 0.0 -> 0)
        let masks = try MLMultiArray(shape: [1, 3, 256, 256], dataType: .float16)
        let posBits = (sam2EncodeFloatToFloat16Bits(8.0) ?? 0).littleEndian
        let negBits = (sam2EncodeFloatToFloat16Bits(-8.0) ?? 0).littleEndian
        masks.withUnsafeMutableBytes { rawBuf, strides in
            let sc = strides[1]
            let sy = strides[2]
            let sx = strides[3]
            for y in 0..<256 {
                for x in 0..<256 {
                    var b = y < 128 ? posBits : negBits
                    let off = (sc + y * sy + x * sx) * 2
                    withUnsafeBytes(of: &b) { rawBuf[off..<(off + 2)].copyBytes(from: $0) }
                }
            }
        }
        let (gray, nonZero) = try sam2ExtractLowResMaskGray8(from: masks, bestIdx: 1)
        XCTAssertEqual(gray.count, 256 * 256)
        XCTAssertEqual(nonZero, 128 * 256)
        XCTAssertEqual(gray[0], 255)
        XCTAssertEqual(gray[200 * 256 + 10], 0)

        // low_res_masks に +Inf が 1 画素混ざると拒否
        masks.withUnsafeMutableBytes { rawBuf, strides in
            var infBits = UInt16(0x7C00).littleEndian
            let off = (strides[1] + 5 * strides[2] + 7 * strides[3]) * 2
            withUnsafeBytes(of: &infBits) { rawBuf[off..<(off + 2)].copyBytes(from: $0) }
        }
        XCTAssertThrowsError(try sam2ExtractLowResMaskGray8(from: masks, bestIdx: 1))
    }

    func testPackedFloat16ExtractAndFillHandlesPaddedStrides() throws {
        // 小さな [1, 2, 4, 4] のパディング付きストライド往復
        let shape = [1, 2, 4, 4]
        let sy = 8 // padding of 4 elems per row
        let sc = 4 * sy
        let total = 2 * sc
        let storage = NSMutableData(length: total * 2)!
        let raw = storage.mutableBytes.assumingMemoryBound(to: UInt16.self)
        // パディングへ NaN を埋めてズレ検出
        for i in 0..<total { raw[i] = 0x7E00 }
        let halfBits = (sam2EncodeFloatToFloat16Bits(0.5) ?? 0).littleEndian
        for c in 0..<2 {
            for y in 0..<4 {
                for x in 0..<4 {
                    raw[c * sc + y * sy + x] = halfBits
                }
            }
        }
        let arr = try MLMultiArray(
            dataPointer: storage.mutableBytes,
            shape: [1, 2, 4, 4],
            dataType: .float16,
            strides: [NSNumber(value: total), NSNumber(value: sc), NSNumber(value: sy), 1],
            deallocator: { _ in withExtendedLifetime(storage) {} }
        )
        let packed = try withExtendedLifetime(storage) {
            try sam2ExtractPackedFloat16(from: arr, expectedShape: shape, label: "test-padded")
        }
        XCTAssertEqual(packed.count, 2 * 4 * 4 * 2)

        // 別パディングストライド配列へ戻す
        let dstStorage = NSMutableData(length: total * 2)!
        let dstArr = try MLMultiArray(
            dataPointer: dstStorage.mutableBytes,
            shape: [1, 2, 4, 4],
            dataType: .float16,
            strides: [NSNumber(value: total), NSNumber(value: sc), NSNumber(value: sy), 1],
            deallocator: { _ in withExtendedLifetime(dstStorage) {} }
        )
        try withExtendedLifetime(dstStorage) {
            try sam2FillPackedFloat16Array(dstArr, expectedShape: shape, packedBytes: packed, label: "test-dst")
        }
        let dstPtr = dstStorage.bytes.assumingMemoryBound(to: UInt16.self)
        XCTAssertEqual(dstPtr[0], halfBits)
        XCTAssertEqual(dstPtr[sc + 3 * sy + 3], halfBits)
        XCTAssertEqual(dstPtr[4], 0) // パディング領域無変更
    }

    func testCEntrypointsRejectInvalidPointCountsAndMissingModels() {
        var outW: UInt32 = 99
        var outH: UInt32 = 99
        var outFound: Int32 = 99
        var status: Int32 = 0
        var errBuf = [UInt8](repeating: 0, count: 256)
        let xs: [Float] = [10.0]
        let ys: [Float] = [10.0]
        let labels: [Int32] = [1]

        // point_count = 0 -> kuraInvalid
        let p0 = "/nonexistent".withCString { mPtr in
            "/tmp".withCString { ePtr in
                xs.withUnsafeBufferPointer { xp in
                    ys.withUnsafeBufferPointer { yp in
                        labels.withUnsafeBufferPointer { lp in
                            kuraMlSam2Decode(
                                mPtr, ePtr, 100, 100, xp.baseAddress, yp.baseAddress, lp.baseAddress,
                                0, &outW, &outH, &outFound, &status, &errBuf, Int64(errBuf.count)
                            )
                        }
                    }
                }
            }
        }
        XCTAssertNil(p0)
        XCTAssertEqual(status, kuraInvalid)

        // point_count = 15 -> kuraInvalid
        let p15 = "/nonexistent".withCString { mPtr in
            "/tmp".withCString { ePtr in
                xs.withUnsafeBufferPointer { xp in
                    ys.withUnsafeBufferPointer { yp in
                        labels.withUnsafeBufferPointer { lp in
                            kuraMlSam2Decode(
                                mPtr, ePtr, 100, 100, xp.baseAddress, yp.baseAddress, lp.baseAddress,
                                15, &outW, &outH, &outFound, &status, &errBuf, Int64(errBuf.count)
                            )
                        }
                    }
                }
            }
        }
        XCTAssertNil(p15)
        XCTAssertEqual(status, kuraInvalid)

        // missing model_dir -> kuraMismatch
        let pMiss = "/nonexistent-sam2-model-dir".withCString { mPtr in
            "/tmp".withCString { ePtr in
                xs.withUnsafeBufferPointer { xp in
                    ys.withUnsafeBufferPointer { yp in
                        labels.withUnsafeBufferPointer { lp in
                            kuraMlSam2Decode(
                                mPtr, ePtr, 100, 100, xp.baseAddress, yp.baseAddress, lp.baseAddress,
                                1, &outW, &outH, &outFound, &status, &errBuf, Int64(errBuf.count)
                            )
                        }
                    }
                }
            }
        }
        XCTAssertNil(pMiss)
        XCTAssertEqual(status, kuraMismatch)

        // encode missing model_dir -> kuraMismatch
        let rgba = [UInt8](repeating: 128, count: 4 * 4 * 4)
        let encStatus = "/nonexistent-sam2-model-dir".withCString { mPtr in
            "/tmp".withCString { ePtr in
                rgba.withUnsafeBufferPointer { rp in
                    kuraMlSam2Encode(
                        mPtr, rp.baseAddress, Int64(rgba.count), 4, 4, 16, ePtr, &errBuf, Int64(errBuf.count)
                    )
                }
            }
        }
        XCTAssertEqual(encStatus, kuraMismatch)
    }
}
