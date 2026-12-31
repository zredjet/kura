import AppKit

/// 「アクセシビリティ > ディスプレイ > 透明度を下げる」がオンなら true。
@_cdecl("kura_reduce_transparency")
public func kuraReduceTransparency() -> Bool {
    NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
}

/// 現在の macOS 外観がダークモードなら true（main ウインドウ構築前の初期背景色決定用・メインスレッド安全）。
@_cdecl("kura_system_is_dark")
public func kuraSystemIsDark() -> Bool {
    let read: () -> Bool = {
        let appearance = NSApplication.shared.effectiveAppearance
        return appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
    }
    if Thread.isMainThread {
        return read()
    }
    return DispatchQueue.main.sync(execute: read)
}
