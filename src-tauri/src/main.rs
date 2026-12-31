/// 大きな確保を OS へすぐ返す（解析・サムネイルのあとにメモリが戻らないのを防ぐ。kura-mac の `alloc`）。SVG のワーカーの
/// ときだけ、確保の量を数えて上限を付ける（ADR-164 (4)）。
#[global_allocator]
static ALLOC: kura_mac::ReturningAllocator = kura_mac::ReturningAllocator::new();

fn main() -> std::process::ExitCode {
    // SVG のワーカーとして起動された（`<アプリ> --kura-svg-worker`）：Tauri を始めずに、標準入力の要求を 1 つ処理して終わる
    // （決定 23。kura-core の `codec_ext::svg_worker`）。確保器の目印で確保の上限を付ける
    if kura_core::codec_ext::svg_worker::is_worker_invocation() {
        return kura_core::codec_ext::svg_worker::serve(&kura_mac::pinned_options(), ALLOC.meter());
    }
    // ML のワーカーとして起動された（`<アプリ> --kura-ml-worker`）：Tauri もログも始めずに、1 要求を処理して即終了する
    // （M26 段 2・ADR-272。プロセス終了時に macOS が Vision／ANE／Metal メモリを 100% 返却する）
    if kura_core::ml_worker::is_worker_invocation() {
        return kura_core::ml_worker::serve(&kura_mac::VisionMlBackend, ALLOC.meter());
    }
    kura_app_lib::run()
}
