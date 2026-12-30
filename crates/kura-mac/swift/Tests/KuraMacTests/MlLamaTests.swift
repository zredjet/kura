import CoreML
import Foundation
import XCTest
@testable import KuraMac

final class MlLamaTests: XCTestCase {
    private let lamaSize = 512

    private func makePaddedFloat16Array(
        sy: Int,
        sc: Int,
        fillValue: Float16,
        corruptAt: (c: Int, y: Int, x: Int, bits: UInt16)? = nil
    ) throws -> (MLMultiArray, NSMutableData) {
        let totalElems = 3 * sc
        let byteLen = totalElems * MemoryLayout<UInt16>.size
        let storage = NSMutableData(length: byteLen)!
        let raw = storage.mutableBytes.assumingMemoryBound(to: UInt16.self)
        // パディング領域へ NaN を敷き詰め、stride 読取がズレていないことも同時検出する
        for i in 0..<totalElems {
            raw[i] = 0x7E00
        }
        let bits = fillValue.bitPattern
        for c in 0..<3 {
            let baseC = c * sc
            for y in 0..<lamaSize {
                let row = baseC + y * sy
                for x in 0..<lamaSize {
                    raw[row + x] = bits
                }
            }
        }
        if let corruptAt {
            raw[corruptAt.c * sc + corruptAt.y * sy + corruptAt.x] = corruptAt.bits
        }
        let arr = try MLMultiArray(
            dataPointer: storage.mutableBytes,
            shape: [1, 3, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
            dataType: .float16,
            strides: [NSNumber(value: totalElems), NSNumber(value: sc), NSNumber(value: sy), 1],
            deallocator: { _ in
                withExtendedLifetime(storage) {}
            }
        )
        return (arr, storage)
    }

    func testExtractValidatedChwResultHandlesPaddedStrides() throws {
        // sy = 576 (> 512), sc = 576 * 520 (> 512 * 512), パディング領域はすべて NaN
        let sy = 576
        let sc = sy * 520
        let (arr, storage) = try makePaddedFloat16Array(sy: sy, sc: sc, fillValue: Float16(0.5))
        let result = try withExtendedLifetime(storage) {
            try extractValidatedChwResult(from: arr)
        }
        XCTAssertEqual(result.count, 3 * lamaSize * lamaSize)
        XCTAssertEqual(result[0], 0.5, accuracy: 0.001)
        XCTAssertEqual(result[result.count - 1], 0.5, accuracy: 0.001)
    }

    func testExtractValidatedChwResultRejectsNonFiniteInData() throws {
        let sy = 544
        let sc = sy * 512
        let (arr, storage) = try makePaddedFloat16Array(
            sy: sy,
            sc: sc,
            fillValue: Float16(0.25),
            corruptAt: (c: 2, y: 511, x: 511, bits: 0x7C00) // +Inf
        )
        XCTAssertThrowsError(
            try withExtendedLifetime(storage) {
                try extractValidatedChwResult(from: arr)
            }
        )
    }

    func testExtractValidatedChwResultRejectsOverlappingAndZeroStrides() throws {
        let totalElems = 3 * lamaSize * lamaSize
        let storage = NSMutableData(length: totalElems * MemoryLayout<UInt16>.size)!
        // 重複ストライド: sy = 256 < width(512)
        let overlap = try MLMultiArray(
            dataPointer: storage.mutableBytes,
            shape: [1, 3, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
            dataType: .float16,
            strides: [NSNumber(value: totalElems), NSNumber(value: 256 * lamaSize), 256, 1],
            deallocator: { _ in withExtendedLifetime(storage) {} }
        )
        XCTAssertThrowsError(
            try withExtendedLifetime(storage) {
                try extractValidatedChwResult(from: overlap)
            }
        )
        // ゼロストライド: sx = 0
        let zeroStride = try MLMultiArray(
            dataPointer: storage.mutableBytes,
            shape: [1, 3, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
            dataType: .float16,
            strides: [NSNumber(value: totalElems), NSNumber(value: lamaSize * lamaSize), NSNumber(value: lamaSize), 0],
            deallocator: { _ in withExtendedLifetime(storage) {} }
        )
        XCTAssertThrowsError(
            try withExtendedLifetime(storage) {
                try extractValidatedChwResult(from: zeroStride)
            }
        )
    }

    func testFillInputArrayHandlesPaddedStrides() throws {
        let sy = 576
        let sc = sy * 512
        let totalElems = 3 * sc
        let storage = NSMutableData(length: totalElems * MemoryLayout<Float>.size)!
        let arr = try MLMultiArray(
            dataPointer: storage.mutableBytes,
            shape: [1, 3, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
            dataType: .float32,
            strides: [NSNumber(value: totalElems), NSNumber(value: sc), NSNumber(value: sy), 1],
            deallocator: { _ in withExtendedLifetime(storage) {} }
        )
        let src = [Float](repeating: 0.75, count: 3 * lamaSize * lamaSize)
        try withExtendedLifetime(storage) {
            try src.withUnsafeBufferPointer { bp in
                guard let base = bp.baseAddress else {
                    XCTFail("expected buffer")
                    return
                }
                try fillInputArray(arr, channels: 3, src: base, label: "test-image")
            }
        }
        let ptr = storage.bytes.assumingMemoryBound(to: Float.self)
        XCTAssertEqual(ptr[0], 0.75, accuracy: 0.0001)
        XCTAssertEqual(ptr[2 * sc + 511 * sy + 511], 0.75, accuracy: 0.0001)
        // パディング領域が書き換えられていないこと
        XCTAssertEqual(ptr[512], 0.0, accuracy: 0.0001)
    }

    func testSingleChannelZeroChannelStrideAndTightLastRow() throws {
        // 1. 単一チャネル（mask [1,1,512,512]）で sc == 0 を受理し、非整列コピーでも安全に書き込める
        let maskStorage = NSMutableData(length: lamaSize * lamaSize * MemoryLayout<Float>.size)!
        let maskArr = try MLMultiArray(
            dataPointer: maskStorage.mutableBytes,
            shape: [1, 1, NSNumber(value: lamaSize), NSNumber(value: lamaSize)],
            dataType: .float32,
            strides: [NSNumber(value: lamaSize * lamaSize), 0, NSNumber(value: lamaSize), 1],
            deallocator: { _ in withExtendedLifetime(maskStorage) {} }
        )
        let maskSrc = [Float](repeating: 1.0, count: lamaSize * lamaSize)
        try withExtendedLifetime(maskStorage) {
            try maskSrc.withUnsafeBufferPointer { bp in
                guard let base = bp.baseAddress else {
                    XCTFail("expected buffer")
                    return
                }
                try fillInputArray(maskArr, channels: 1, src: base, label: "test-mask-sc0")
            }
        }
        let maskPtr = maskStorage.bytes.assumingMemoryBound(to: Float.self)
        XCTAssertEqual(maskPtr[0], 1.0, accuracy: 0.0001)
        XCTAssertEqual(maskPtr[lamaSize * lamaSize - 1], 1.0, accuracy: 0.0001)

        // 2. タイト最終行（sy = 544, sc = 511*544 + 512 = 278496）を誤拒否せず正確に読み出せる
        let sy = 544
        let sc = 511 * sy + lamaSize
        XCTAssertEqual(sc, 278_496)
        let (tightArr, tightStorage) = try makePaddedFloat16Array(sy: sy, sc: sc, fillValue: Float16(0.6))
        let tightOut = try withExtendedLifetime(tightStorage) {
            try extractValidatedChwResult(from: tightArr)
        }
        XCTAssertEqual(tightOut.count, 3 * lamaSize * lamaSize)
        XCTAssertEqual(tightOut[0], 0.6, accuracy: 0.002)
        XCTAssertEqual(tightOut[tightOut.count - 1], 0.6, accuracy: 0.002)
    }
}
