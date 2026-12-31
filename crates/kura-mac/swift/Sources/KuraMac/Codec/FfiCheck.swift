// kura_mac_ffi.h の関数のプロトタイプ（C から取り込んだ宣言）と、@_cdecl で定義した関数の型が同じことを、コンパイル時に
// 照合する（食い違えばこのファイルがコンパイルできない）。Rust の宣言（bridge.rs）とヘッダは、abi.rs のテストが照合する。
//
// 型はヘッダの宣言で決め（1 つ目の文）、定義をその型として受ける（2 つ目の文）。1 つの式にすると、関数の型の変換
// （引数の Optional を外すなど）で両方に合う型が選ばれて、食い違いを見逃す。
import KuraMacC

/// ヘッダの宣言の型。
private struct HeaderSignature<T> {
    init(_: T) {}
    /// 定義がヘッダの宣言と同じ型か（違えばコンパイルできない）。
    func check(_: T) {}
}

/// 型を照合するだけで、呼ばない。
private func checkFfiSignatures() {
    let ffiAbi = HeaderSignature(kura_ffi_abi)
    ffiAbi.check(kuraFfiAbi)
    let ffiLayout = HeaderSignature(kura_ffi_layout)
    ffiLayout.check(kuraFfiLayout)
    let debugStats = HeaderSignature(kura_debug_stats)
    debugStats.check(kuraDebugStats)
    let callCancel = HeaderSignature(kura_ffi_call_cancel)
    callCancel.check(kuraFfiCallCancel)

    let imgOpen = HeaderSignature(kura_img_open)
    imgOpen.check(kuraImgOpen)
    let imgBegin = HeaderSignature(kura_img_begin)
    imgBegin.check(kuraImgBegin)
    let imgReadRows = HeaderSignature(kura_img_read_rows)
    imgReadRows.check(kuraImgReadRows)
    let imgCopyIcc = HeaderSignature(kura_img_copy_icc)
    imgCopyIcc.check(kuraImgCopyIcc)
    let imgClose = HeaderSignature(kura_img_close)
    imgClose.check(kuraImgClose)

    let audOpen = HeaderSignature(kura_aud_open)
    audOpen.check(kuraAudOpen)
    let audRead = HeaderSignature(kura_aud_read)
    audRead.check(kuraAudRead)
    let audClose = HeaderSignature(kura_aud_close)
    audClose.check(kuraAudClose)

    let aacOpen = HeaderSignature(kura_aac_open)
    aacOpen.check(kuraAacOpen)
    let aacWrite = HeaderSignature(kura_aac_write)
    aacWrite.check(kuraAacWrite)
    let aacFinish = HeaderSignature(kura_aac_finish)
    aacFinish.check(kuraAacFinish)
    let aacCopy = HeaderSignature(kura_aac_copy)
    aacCopy.check(kuraAacCopy)
    let aacClose = HeaderSignature(kura_aac_close)
    aacClose.check(kuraAacClose)

    let codecCaps = HeaderSignature(kura_codec_caps)
    codecCaps.check(kuraCodecCaps)

    let detectHorizon = HeaderSignature(kura_detect_horizon)
    detectHorizon.check(kuraDetectHorizon)

    let mlMaskRun = HeaderSignature(kura_ml_mask_run)
    mlMaskRun.check(kuraMlMaskRun)
    let mlMaskCopy = HeaderSignature(kura_ml_mask_copy)
    mlMaskCopy.check(kuraMlMaskCopy)
    let mlMaskClose = HeaderSignature(kura_ml_mask_close)
    mlMaskClose.check(kuraMlMaskClose)
    let mlEnvInfo = HeaderSignature(kura_ml_env_info)
    mlEnvInfo.check(kuraMlEnvInfo)

    let mlCompileModel = HeaderSignature(kura_ml_compile_model)
    mlCompileModel.check(kuraMlCompileModel)
    let mlDownloadFile = HeaderSignature(kura_ml_download_file)
    mlDownloadFile.check(kuraMlDownloadFile)

    let mlLamaRun = HeaderSignature(kura_ml_lama_run)
    mlLamaRun.check(kuraMlLamaRun)
    let mlLamaCopy = HeaderSignature(kura_ml_lama_copy)
    mlLamaCopy.check(kuraMlLamaCopy)
    let mlLamaClose = HeaderSignature(kura_ml_lama_close)
    mlLamaClose.check(kuraMlLamaClose)

    let mlSam2Encode = HeaderSignature(kura_ml_sam2_encode)
    mlSam2Encode.check(kuraMlSam2Encode)
    let mlSam2Decode = HeaderSignature(kura_ml_sam2_decode)
    mlSam2Decode.check(kuraMlSam2Decode)

    let mlBirefnetRun = HeaderSignature(kura_ml_birefnet_run)
    mlBirefnetRun.check(kuraMlBirefnetRun)
}
