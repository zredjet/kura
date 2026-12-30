// Core ML モデルのコンパイル（MLModel.compileModel）と HTTPS ストリーミング取得（URLSession.ephemeral）
// （M32b-1。ADR-288）。
//
// 書き方の規則（Bridge.swift・MlMask.swift と同じ）：
// - `!`・`try!`・`as!`・あふれ未検証算術・範囲未検証添字を一切使わない。
// - Core ML / Foundation の一時オブジェクトは `autoreleasepool { ... }` で解放する。
// - HTTP 通信は `URLSessionConfiguration.ephemeral`（キャッシュ・Cookie ゼロ）かつ
//   初期 URL・リダイレクト先ともに `https` スキームのみ許可する。
// - 出力ファイルは `O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW`（0600）で排他作成し、
//   エラー・中止・サイズ上限超過時は必ず unlink して残骸を残さない。
import CoreML
import Darwin
import Foundation
import KuraMacC

private let progressThrottleBytes: Int64 = 64 * 1024
private let progressThrottleNs: UInt64 = 50_000_000

/// パス文字列の `lstat` でシンボリックリンクでない通常ディレクトリかを検証する。
private func isRealDirectory(_ path: String) -> Bool {
    var st = stat()
    guard lstat(path, &st) == 0 else { return false }
    return (st.st_mode & S_IFMT) == S_IFDIR
}

/// パスが存在するか（`lstat` でシンボリックリンクも含め非追従判定）。
private func pathExistsNoFollow(_ path: String) -> Bool {
    var st = stat()
    return lstat(path, &st) == 0
}

/// Core ML `.mlpackage` ディレクトリを `.mlmodelc` へコンパイルして `dst_mlmodelc` へ配置する。
@_cdecl("kura_ml_compile_model")
public func kuraMlCompileModel(
    _ srcMlpackage: UnsafePointer<CChar>?,
    _ dstMlmodelc: UnsafePointer<CChar>?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    autoreleasepool {
        guard let srcMlpackage, let dstMlmodelc else {
            writeError("モデルコンパイルのパス引数が空です", err, errCap)
            return kuraInvalid
        }
        let srcPath = String(cString: srcMlpackage)
        let dstPath = String(cString: dstMlmodelc)
        guard srcPath.hasPrefix("/"), dstPath.hasPrefix("/"), !srcPath.isEmpty, !dstPath.isEmpty else {
            writeError("モデルコンパイルには絶対パスが必要です", err, errCap)
            return kuraInvalid
        }
        guard isRealDirectory(srcPath) else {
            writeError("コンパイル元の .mlpackage ディレクトリが見つからないか不正です", err, errCap)
            return kuraInvalid
        }
        guard !pathExistsNoFollow(dstPath) else {
            writeError("コンパイル先の .mlmodelc が既に存在します", err, errCap)
            return kuraInvalid
        }
        let dstURL = URL(fileURLWithPath: dstPath)
        let parentPath = dstURL.deletingLastPathComponent().path
        guard isRealDirectory(parentPath) else {
            writeError("コンパイル先の親フォルダが通常ディレクトリではありません", err, errCap)
            return kuraInvalid
        }

        let srcURL = URL(fileURLWithPath: srcPath)
        do {
            let compiledURL = try MLModel.compileModel(at: srcURL)
            var moved = false
            defer {
                if !moved {
                    try? FileManager.default.removeItem(at: compiledURL)
                }
            }
            do {
                try FileManager.default.moveItem(at: compiledURL, to: dstURL)
                moved = true
                return kuraOK
            } catch {
                // 既存の dstURL を誤って削除しない（自前の一時出力 compiledURL のみ defer で掃除）
                writeError(
                    "コンパイル済みモデルの配置に失敗しました: \(error.localizedDescription)",
                    err,
                    errCap
                )
                return kuraFailed
            }
        } catch {
            writeError(
                "Core ML モデルのコンパイルに失敗しました: \(error.localizedDescription)",
                err,
                errCap
            )
            return kuraFailed
        }
    }
}

/// 1 バイト残らずファイル記述子へ書き込む（EINTR・部分書込対応）。
private func writeAll(fd: Int32, data: Data) -> Int32 {
    if data.isEmpty { return 0 }
    return data.withUnsafeBytes { rawBuf -> Int32 in
        guard let base = rawBuf.baseAddress else { return 0 }
        var written = 0
        let total = rawBuf.count
        while written < total {
            let n = Darwin.write(fd, base.advanced(by: written), total - written)
            if n > 0 {
                written += n
            } else if n < 0 {
                let code = errno
                if code == EINTR {
                    continue
                }
                return code
            } else {
                return EIO
            }
        }
        return 0
    }
}

/// `URLSessionDataDelegate` による HTTPS 専用・上限厳守・即時キャンセル可能なファイル取得。
private final class ModelDownloadDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private let maxBytes: Int64
    private let progress: kura_progress_fn?
    private let progressCtx: UnsafeMutableRawPointer?
    private let cancelFn: kura_cancel_fn?
    private let cancelCtx: UnsafeMutableRawPointer?
    private let done = DispatchSemaphore(value: 0)

    private var fd: Int32
    private var received: Int64 = 0
    private var expectedTotal: Int64 = -1
    private var lastReportedBytes: Int64 = 0
    private var lastReportedNs: UInt64 = 0
    private var failure: CodecFailure?
    private var finished = false
    private weak var task: URLSessionDataTask?

    init(
        fd: Int32,
        maxBytes: Int64,
        progress: kura_progress_fn?,
        progressCtx: UnsafeMutableRawPointer?,
        cancelFn: kura_cancel_fn?,
        cancelCtx: UnsafeMutableRawPointer?
    ) {
        self.fd = fd
        self.maxBytes = maxBytes
        self.progress = progress
        self.progressCtx = progressCtx
        self.cancelFn = cancelFn
        self.cancelCtx = cancelCtx
        super.init()
    }

    func attach(task: URLSessionDataTask) {
        lock.lock()
        self.task = task
        lock.unlock()
    }

    private func isCanceledLocked() -> Bool {
        if finished {
            return false
        }
        return canceled(cancelFn, cancelCtx)
    }

    func pollCancel() {
        lock.lock()
        if finished || failure != nil {
            lock.unlock()
            return
        }
        let shouldCancel = canceled(cancelFn, cancelCtx)
        var currentTask: URLSessionDataTask?
        if shouldCancel {
            setFailureLocked(CodecFailure.canceled)
            currentTask = task
        }
        lock.unlock()
        currentTask?.cancel()
    }

    func waitForCompletion() -> CodecFailure? {
        done.wait()
        lock.lock()
        closeFileLocked(sync: failure == nil)
        let result = failure
        lock.unlock()
        return result
    }

    private func setFailureLocked(_ f: CodecFailure) {
        if failure == nil {
            failure = f
        }
    }

    private func closeFileLocked(sync: Bool) {
        guard fd >= 0 else { return }
        let currentFd = fd
        fd = -1
        if sync {
            while Darwin.fsync(currentFd) != 0 {
                let code = errno
                if code == EINTR {
                    continue
                }
                setFailureLocked(
                    CodecFailure.failed("ダウンロードファイルの永続化（fsync）に失敗しました（errno=\(code)）")
                )
                break
            }
        }
        if Darwin.close(currentFd) != 0 {
            let code = errno
            if sync {
                setFailureLocked(
                    CodecFailure.failed("ダウンロードファイルのクローズに失敗しました（errno=\(code)）")
                )
            }
        }
    }

    private func signalDoneLocked() {
        if !finished {
            finished = true
            done.signal()
        }
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        lock.lock()
        if isCanceledLocked() {
            setFailureLocked(CodecFailure.canceled)
            lock.unlock()
            completionHandler(nil)
            return
        }
        lock.unlock()
        guard let nextURL = request.url,
              nextURL.scheme?.lowercased() == "https",
              let host = nextURL.host,
              !host.isEmpty
        else {
            lock.lock()
            setFailureLocked(CodecFailure.invalid("HTTPS 以外へのリダイレクトは許可されていません"))
            lock.unlock()
            completionHandler(nil)
            return
        }
        var sanitized = request
        sanitized.cachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        sanitized.httpShouldHandleCookies = false
        sanitized.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        completionHandler(sanitized)
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive response: URLResponse,
        completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
    ) {
        lock.lock()
        if isCanceledLocked() {
            setFailureLocked(CodecFailure.canceled)
            lock.unlock()
            completionHandler(.cancel)
            return
        }
        lock.unlock()
        guard let http = response as? HTTPURLResponse else {
            lock.lock()
            setFailureLocked(CodecFailure.failed("HTTP 応答を受け取れませんでした"))
            lock.unlock()
            completionHandler(.cancel)
            return
        }
        guard http.statusCode == 200 else {
            lock.lock()
            setFailureLocked(CodecFailure.failed("ダウンロードに失敗しました（HTTP \(http.statusCode)）"))
            lock.unlock()
            completionHandler(.cancel)
            return
        }
        let expected = response.expectedContentLength
        if expected > 0 && expected > maxBytes {
            lock.lock()
            setFailureLocked(
                CodecFailure.limit("応答サイズ（\(expected) バイト）が上限（\(maxBytes) バイト）を超えています")
            )
            lock.unlock()
            completionHandler(.cancel)
            return
        }
        lock.lock()
        expectedTotal = expected > 0 ? expected : maxBytes
        lock.unlock()
        completionHandler(.allow)
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive data: Data
    ) {
        let chunkLen = Int64(data.count)
        lock.lock()
        if isCanceledLocked() {
            setFailureLocked(CodecFailure.canceled)
            lock.unlock()
            dataTask.cancel()
            return
        }
        if failure != nil || fd < 0 {
            lock.unlock()
            dataTask.cancel()
            return
        }
        let (nextTotal, overflow) = received.addingReportingOverflow(chunkLen)
        if overflow || nextTotal > maxBytes {
            setFailureLocked(
                CodecFailure.limit("ダウンロードサイズが上限（\(maxBytes) バイト）を超えました")
            )
            lock.unlock()
            dataTask.cancel()
            return
        }
        let currentFd = fd
        lock.unlock()

        let writeErr = writeAll(fd: currentFd, data: data)
        if writeErr != 0 {
            lock.lock()
            setFailureLocked(CodecFailure.failed("ダウンロードファイルの書き込みに失敗しました（errno=\(writeErr)）"))
            lock.unlock()
            dataTask.cancel()
            return
        }

        let nowNs = DispatchTime.now().uptimeNanoseconds
        var emit: (Int64, Int64)?
        lock.lock()
        received = nextTotal
        if !finished {
            let deltaBytes = received - lastReportedBytes
            let deltaNs = nowNs >= lastReportedNs ? (nowNs - lastReportedNs) : progressThrottleNs
            if deltaBytes >= progressThrottleBytes || deltaNs >= progressThrottleNs || received == expectedTotal {
                lastReportedBytes = received
                lastReportedNs = nowNs
                emit = (received, expectedTotal)
            }
        }
        lock.unlock()

        if let (got, total) = emit, let progress {
            progress(progressCtx, got, total)
        }
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didCompleteWithError error: Error?
    ) {
        var finalProgress: (Int64, Int64)?
        lock.lock()
        if let error {
            let nsErr = error as NSError
            if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
                if isCanceledLocked() {
                    setFailureLocked(CodecFailure.canceled)
                } else {
                    setFailureLocked(CodecFailure.failed("ダウンロードが中断されました"))
                }
            } else {
                setFailureLocked(
                    CodecFailure.failed("ネットワーク通信に失敗しました: \(error.localizedDescription)")
                )
            }
        }
        closeFileLocked(sync: failure == nil)
        if failure == nil && received != lastReportedBytes {
            lastReportedBytes = received
            finalProgress = (received, expectedTotal)
        }
        if finalProgress == nil {
            signalDoneLocked()
            lock.unlock()
            return
        }
        lock.unlock()

        // 完了バリア発火前に必ず最終進捗コールバックを同期完了させ、progressCtx の UAF を防ぐ
        if let (got, total) = finalProgress, let progress {
            progress(progressCtx, got, total)
        }

        lock.lock()
        signalDoneLocked()
        lock.unlock()
    }
}

/// HTTPS URL から `dest_path`（新規排他ファイル・0600・最大 `max_bytes` バイト）へストリーミング取得する。
@_cdecl("kura_ml_download_file")
public func kuraMlDownloadFile(
    _ urlPtr: UnsafePointer<CChar>?,
    _ destPathPtr: UnsafePointer<CChar>?,
    _ maxBytes: Int64,
    _ progress: kura_progress_fn?,
    _ progressCtx: UnsafeMutableRawPointer?,
    _ cancel: kura_cancel_fn?,
    _ cancelCtx: UnsafeMutableRawPointer?,
    _ err: UnsafeMutablePointer<UInt8>?,
    _ errCap: Int64
) -> Int32 {
    autoreleasepool {
        guard let urlPtr, let destPathPtr, maxBytes >= 0 else {
            writeError("ダウンロード引数が不正です", err, errCap)
            return kuraInvalid
        }
        let urlStr = String(cString: urlPtr)
        let destPath = String(cString: destPathPtr)
        guard let parsedURL = URL(string: urlStr),
              parsedURL.scheme?.lowercased() == "https",
              let host = parsedURL.host,
              !host.isEmpty
        else {
            writeError("ダウンロードは HTTPS URL のみ許可されています", err, errCap)
            return kuraInvalid
        }
        guard destPath.hasPrefix("/"), !destPath.isEmpty else {
            writeError("保存先には絶対パスが必要です", err, errCap)
            return kuraInvalid
        }
        if canceled(cancel, cancelCtx) {
            writeError("中止しました", err, errCap)
            return kuraCanceled
        }

        // POSIX O_CREAT | O_EXCL | O_NOFOLLOW (0600) でシンボリックリンク非追従・既存上書き拒否
        let fd = Darwin.open(destPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, S_IRUSR | S_IWUSR)
        guard fd >= 0 else {
            let code = errno
            writeError("保存先ファイルを作成できません（errno=\(code)）", err, errCap)
            return kuraFailed
        }

        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.requestCachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        config.timeoutIntervalForRequest = 30
        config.timeoutIntervalForResource = 3600
        config.waitsForConnectivity = false

        let delegateQueue = OperationQueue()
        delegateQueue.maxConcurrentOperationCount = 1
        delegateQueue.name = "dev.kura.ml-model-download"

        let delegate = ModelDownloadDelegate(
            fd: fd,
            maxBytes: maxBytes,
            progress: progress,
            progressCtx: progressCtx,
            cancelFn: cancel,
            cancelCtx: cancelCtx
        )
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: delegateQueue)
        var request = URLRequest(url: parsedURL)
        request.cachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        request.httpShouldHandleCookies = false
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        let task = session.dataTask(with: request)
        delegate.attach(task: task)

        // ネットワーク待機中でも 50ms 以内に中止を反映するタイマー
        let timerQueue = DispatchQueue(label: "dev.kura.ml-model-download-cancel")
        let timerDone = DispatchSemaphore(value: 0)
        let timer = DispatchSource.makeTimerSource(queue: timerQueue)
        timer.schedule(deadline: .now() + .milliseconds(50), repeating: .milliseconds(50))
        timer.setEventHandler {
            delegate.pollCancel()
        }
        timer.setCancelHandler {
            timerDone.signal()
        }
        timer.resume()

        task.resume()
        let failure = delegate.waitForCompletion()

        // 実行中のキャンセルタイマーおよび URLSession デリゲートキューの完了を同期待機してから返却する
        timer.cancel()
        timerDone.wait()
        timerQueue.sync {}
        if let failure {
            session.invalidateAndCancel()
            delegateQueue.waitUntilAllOperationsAreFinished()
            _ = Darwin.unlink(destPath)
            return report(failure, err, errCap)
        }
        session.finishTasksAndInvalidate()
        delegateQueue.waitUntilAllOperationsAreFinished()
        return kuraOK
    }
}
