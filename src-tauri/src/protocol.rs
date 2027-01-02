//! `kura://localhost/...` のカスタムプロトコル（docs/architecture.md §4）。
//! サムネイル・ジャケット・元ファイル・再生用ファイル・波形のレベル・アニメのストリップを返す。Range は 1 区間・1 回 4MB まで。
//! 試聴の PCM（`/pcm`）はその場で WAV にして返す（kura-core の `asset::pcm`。ジョブにしない。決定 8）。
//! エディタの表示のタイル（`/edit`。M12）は、エディタが表示した今か直前の値からその場で作る（kura-core の `edit::editor::tile`）。
//! グリッドの実波形（`/wave`。M13）は、波形のレベルのファイルからその場で棒の PNG にする（kura-core の `asset::wave`）。
//!
//! 受け付けの判定（WebView のラベル・Origin・メソッド）と応答のヘッダは kura-core の `serve::access`
//! （§4.1。CI で回す純粋な関数）が決め、ここは HTTP の型に変換するだけ。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use kura_core::asset::{model as model_asset, pcm, wave};
use kura_core::edit::EngineServices;
use kura_core::library::Layout;
use kura_core::serve::{
    ALLOWED_METHODS, Admit, AppOrigin, RangeRequest, Route, admit, content_type, parse_orbit_query,
    parse_range, parse_route, pcm_source, preflight_headers, resolve, response_headers,
};
use kura_editor_runtime::audio::peaks as edit_audio_peaks;
use kura_editor_runtime::audio::serve as edit_audio;
use kura_editor_runtime::{
    CompareTileRequest, LayerTileRequest, MaskTileRequest, SelectionTileRequest, TileFormat,
    TileRequest, tile,
};
use tauri::http::{HeaderName, HeaderValue, Request, Response, StatusCode, header};
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// 受け付けの判定の結果。
pub enum Gate {
    /// 読んで返す（呼ぶ側で spawn_blocking して [`respond`] を呼ぶ）。
    Serve { head: bool },
    /// この応答で終える（拒否する・事前確認）。ファイルには触れていない。
    Done(Response<Vec<u8>>),
}

/// 受け付けの判定（ファイルに触る前。spawn_blocking の前に呼ぶ）。`label` は要求を出した WebView。
pub fn gate(label: &str, request: &Request<Vec<u8>>, origin: &AppOrigin) -> Gate {
    let method = request.method().as_str();
    // 読めない Origin（ASCII でないなど）はアプリの origin と違うものとして拒否する
    let request_origin = request
        .headers()
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or("<invalid>"));
    let response = match admit(label, method, request_origin, origin) {
        Admit::Serve { head } => return Gate::Serve { head },
        Admit::Preflight => {
            let mut response = empty(StatusCode::NO_CONTENT);
            for (name, value) in preflight_headers() {
                insert(&mut response, name, value);
            }
            decorate(&mut response, origin);
            response
        }
        Admit::Reject { status, cors } => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN);
            let mut response = empty(code);
            if code == StatusCode::METHOD_NOT_ALLOWED {
                insert(&mut response, "Allow", ALLOWED_METHODS);
            }
            if cors {
                decorate(&mut response, origin);
            }
            response
        }
    };
    tracing::debug!(
        label,
        method,
        uri = %request.uri(),
        origin = request_origin.unwrap_or("-"),
        status = response.status().as_u16(),
        acao = acao_of(&response),
        "kura://（受付時に応答しました）"
    );
    Gate::Done(response)
}

/// ログに出す ACAO（なければ `-`）。
fn acao_of(response: &Response<Vec<u8>>) -> &str {
    response
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
}

/// 受け付けた要求（main から）に応答する（ファイルを開くのでブロックする。呼ぶ側で spawn_blocking する）。
pub fn respond(
    app: &AppHandle,
    request: &Request<Vec<u8>>,
    origin: &AppOrigin,
    head: bool,
) -> Response<Vec<u8>> {
    let session = app.try_state::<AppState>().and_then(|s| s.current());
    let served = session.as_ref().map(|s| Served {
        layout: s.library().layout(),
        engine: s.engine(),
        db: Some(s.library().db()),
    });
    let response = reply(served.as_ref(), request, origin, head);
    tracing::debug!(
        label = kura_core::serve::MAIN_WEBVIEW,
        method = request.method().as_str(),
        uri = %request.uri(),
        origin = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-"),
        range = range_of(request).unwrap_or("-"),
        status = response.status().as_u16(),
        bytes = response.body().len(),
        acao = acao_of(&response),
        "kura://"
    );
    response
}

/// 開いているライブラリのうち、kura:// が使うもの（ファイルの置き場所・エンジン・DB）。
struct Served<'a> {
    layout: &'a Layout,
    engine: Option<&'a Arc<EngineServices>>,
    db: Option<&'a kura_core::db::Db>,
}

/// ライブラリ（開いていなければ None で 503）から応答し、main への応答のヘッダを付ける。
fn reply(
    served: Option<&Served<'_>>,
    request: &Request<Vec<u8>>,
    origin: &AppOrigin,
    head: bool,
) -> Response<Vec<u8>> {
    let mut response = answer(
        served,
        request.uri().path(),
        request.uri().query(),
        range_of(request),
        head,
    );
    decorate(&mut response, origin);
    response
}

fn range_of(request: &Request<Vec<u8>>) -> Option<&str> {
    request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
}

/// パスの内容を返す（ヘッダの飾りは呼ぶ側）。
fn answer(
    served: Option<&Served<'_>>,
    path: &str,
    query: Option<&str>,
    range: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(served) = served else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let Some(route) = parse_route(path) else {
        return empty(StatusCode::NOT_FOUND);
    };
    if let Route::Pcm { hash, start, end } = &route {
        return pcm_response(served, hash, *start, *end, route.cache_control(), head);
    }
    if let Route::Wave { hash, version } = &route {
        return wave_response(served, hash, *version, route.cache_control(), head);
    }
    if let Route::ModelMesh { hash } = &route {
        return model_mesh_response(served, hash, route.cache_control(), head);
    }
    if let Route::ModelOrbit { hash } = &route {
        return model_orbit_response(served, hash, query, route.cache_control(), head);
    }
    if let Route::EditPcm {
        session,
        rev,
        start,
        end,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        let body = edit_audio::serve_pcm(engine, session, *rev, *start, *end);
        return pcm_body_response(body, route.cache_control(), head);
    }
    if let Route::EditSpec {
        session,
        key,
        channel,
        level,
        tile,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        return match kura_editor_runtime::audio::spec::serve_spec(
            engine, session, key, channel, *level, *tile,
        ) {
            Ok(body) => bytes_response(
                body,
                "application/octet-stream",
                route.cache_control(),
                head,
            ),
            Err(err) => {
                tracing::debug!(%err, "kura:// のエディタのスペクトルのタイルを返せません");
                empty(
                    StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                )
            }
        };
    }
    if let Route::EditDyn {
        session,
        key,
        bin,
        tile,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        return match kura_editor_runtime::audio::dynamics::serve_dynamics(
            engine, session, key, *bin, *tile,
        ) {
            Ok(body) => bytes_response(
                body,
                "application/octet-stream",
                route.cache_control(),
                head,
            ),
            Err(err) => {
                tracing::debug!(%err, "kura:// のエディタの圧縮量のタイルを返せません");
                empty(
                    StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                )
            }
        };
    }
    if let Route::EditPeaks {
        session,
        rev,
        bin,
        tile,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        return match edit_audio_peaks::serve_peaks(engine, session, *rev, *bin, *tile) {
            Ok(body) => bytes_response(
                body,
                "application/octet-stream",
                route.cache_control(),
                head,
            ),
            Err(err) => {
                tracing::debug!(%err, "kura:// のエディタの波形のレベルを返せません");
                empty(
                    StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                )
            }
        };
    }
    if let Route::EditAuditionPcm {
        session,
        id,
        start,
        end,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        let body = edit_audio::serve_audition_pcm(engine, session, id, *start, *end);
        return pcm_body_response(body, route.cache_control(), head);
    }
    if let Route::EditInputPcm {
        session,
        start,
        end,
    } = &route
    {
        let Some(engine) = served.engine else {
            return empty(StatusCode::SERVICE_UNAVAILABLE);
        };
        let body = edit_audio::serve_input_pcm(engine, session, *start, *end);
        return pcm_body_response(body, route.cache_control(), head);
    }
    if let Route::Edit {
        session,
        rev,
        level,
        frame,
        tx,
        ty,
        png,
    } = &route
    {
        let req = TileRequest {
            session,
            rev: *rev,
            level: *level,
            frame: *frame,
            tx: *tx,
            ty: *ty,
            format: if *png {
                TileFormat::Png
            } else {
                TileFormat::Rgba
            },
        };
        return edit_response(served, &req, route.cache_control(), head);
    }
    if let Route::EditCompare {
        session,
        key,
        level,
        frame,
        tx,
        ty,
        png,
    } = &route
    {
        let req = CompareTileRequest {
            session,
            key,
            level: *level,
            frame: *frame,
            tx: *tx,
            ty: *ty,
            format: if *png {
                TileFormat::Png
            } else {
                TileFormat::Rgba
            },
        };
        return edit_compare_response(served, &req, route.cache_control(), head);
    }
    if let Route::EditSelection {
        session,
        generation,
        level,
        tx,
        ty,
    } = &route
    {
        let req = SelectionTileRequest {
            session,
            generation: *generation,
            level: *level,
            tx: *tx,
            ty: *ty,
        };
        return edit_selection_response(served, &req, route.cache_control(), head);
    }
    if let Route::EditMask {
        session,
        key,
        level,
        tx,
        ty,
    } = &route
    {
        let req = MaskTileRequest {
            session,
            key,
            level: *level,
            tx: *tx,
            ty: *ty,
        };
        return edit_mask_response(served, &req, route.cache_control(), head);
    }
    if let Route::EditLayer {
        session,
        key,
        level,
        tx,
        ty,
    } = &route
    {
        let req = LayerTileRequest {
            session,
            key,
            level: *level,
            tx: *tx,
            ty: *ty,
        };
        return edit_layer_response(served, &req, route.cache_control(), head);
    }
    let Some(file) = resolve(served.layout, &route) else {
        return empty(StatusCode::NOT_FOUND);
    };
    serve_file(&file, range, route.cache_control(), head).unwrap_or_else(|err| {
        tracing::warn!(%err, path = %file.display(), "kura:// のファイルを読めませんでした");
        empty(StatusCode::INTERNAL_SERVER_ERROR)
    })
}

/// 試聴の PCM（WAV）をその場で作って返す（Range は見ない。範囲はパスのフレームで決まる）。音声がなければ 404、エンジンが
/// なければ・予算が空いていなければ 503、範囲が音声の外・長すぎれば 416、ディスクの空きが足りず長い音声の作業用の
/// ファイルを作れなければ 507、読んでいる途中にライブラリを閉じた・切り替えたら 409（`AppState::close` →
/// `LibrarySession::close` が中止のフラグを立てる。M13 段 7）。状態は `PcmError::status` をそのまま返す。本文はない。
fn pcm_response(
    served: &Served<'_>,
    hash: &str,
    start: u64,
    end: u64,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(source) = pcm_source(served.layout, hash) else {
        return empty(StatusCode::NOT_FOUND);
    };
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    // 読んだ結果は、そのライブラリのストアに保持する（閉じると手放す。M11 の検証 E2）
    let body = match pcm::serve(engine, served.layout.root(), hash, &source, start, end) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, hash, start, end, "kura:// の試聴の PCM を返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "audio/wav", cache_control, head)
}

/// その場で作った PCM（エディタの `/edit/…/pcm/…`）の応答：エラーは状態（404・416・503・500）に変換する。
fn pcm_body_response(
    body: Result<Vec<u8>, pcm::PcmError>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    match body {
        Ok(body) => bytes_response(body, "audio/wav", cache_control, head),
        Err(err) => {
            tracing::debug!(%err, "kura:// のエディタの PCM を返せません");
            empty(StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }
}

/// その場で作った内容の 200 の応答（`Content-Type`・`Content-Length`・`Cache-Control`。HEAD は本文を付けない）。
fn bytes_response(
    body: Vec<u8>,
    content_type: &str,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, body.len());
    if let Some(cache_control) = cache_control {
        builder = builder.header(header::CACHE_CONTROL, cache_control);
    }
    builder
        .body(if head { Vec::new() } else { body })
        .unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR))
}

/// グリッドの実波形（棒のアルファの PNG）をその場で作って返す（Range は見ない）。レベルのファイルがない・形のバージョンが違えば 404、
/// エンジンがなければ 503、レベルのファイルが壊れていれば 500。内容は (ハッシュ, 形のバージョン) で決まるので immutable。
fn wave_response(
    served: &Served<'_>,
    hash: &str,
    version: u32,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match wave::serve(engine, served.layout, hash, version) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, hash, version, "kura:// の実波形を返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "image/png", cache_control, head)
}

fn ensure_registered_model(served: &Served<'_>, hash: &str) -> bool {
    let Some(db) = served.db else {
        return false;
    };
    db.read(|conn| Ok(kura_core::serve::is_registered_model_hash(conn, hash)))
        .unwrap_or(false)
}

/// 3D モデルの対話表示バイナリパック（`/model/{hash}/mesh`：`KMSH` v1）。上限超過は 413。
fn model_mesh_response(
    served: &Served<'_>,
    hash: &str,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    if !ensure_registered_model(served, hash) {
        return empty(StatusCode::NOT_FOUND);
    }
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match model_asset::serve_mesh(engine, served.layout, hash) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, hash, "kura:// の 3D メッシュパックを返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    let mut response = bytes_response(body, "application/octet-stream", cache_control, head);
    insert(
        &mut response,
        "X-Kura-Mesh-Version",
        &model_asset::MESH_VERSION.to_string(),
    );
    response
}

/// 3D モデルのソフトウェア回転描画 PNG（`/model/{hash}/orbit?yaw=...&pitch=...&w=...`）。
fn model_orbit_response(
    served: &Served<'_>,
    hash: &str,
    query: Option<&str>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    if !ensure_registered_model(served, hash) {
        return empty(StatusCode::NOT_FOUND);
    }
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let (yaw, pitch, width) = parse_orbit_query(query);
    let body = match model_asset::serve_orbit(engine, served.layout, hash, yaw, pitch, width) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, hash, yaw, pitch, width, "kura:// の 3D 回転画像を返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "image/png", cache_control, head)
}

/// エディタの表示のタイル（RGBA8 の行か PNG）をその場で作って返す（Range は見ない）。表示した今か直前の rev・レベルの有効な
/// タイルでなければ 404、エンジンがなければ 503。内容は (セッション, rev, レベル, フレーム, タイル) で決まるので immutable。
fn edit_response(
    served: &Served<'_>,
    req: &TileRequest<'_>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match tile::serve(engine, req) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, session = req.session, rev = req.rev, "kura:// のエディタのタイルを返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    let content_type = match req.format {
        TileFormat::Png => "image/png",
        TileFormat::Rgba => "application/octet-stream",
    };
    bytes_response(body, content_type, cache_control, head)
}

/// 画像エディタの比較表示タイル（`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}[.png]`）をその場で作って返す。
fn edit_compare_response(
    served: &Served<'_>,
    req: &CompareTileRequest<'_>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match tile::serve_compare(engine, req) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(%err, session = req.session, key = req.key, "kura:// の比較タイルを返せません");
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    let content_type = match req.format {
        TileFormat::Png => "image/png",
        TileFormat::Rgba => "application/octet-stream",
    };
    bytes_response(body, content_type, cache_control, head)
}

/// 画像エディタの選択範囲マスクタイル（`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`）を生 `Gray8` で返す。
fn edit_selection_response(
    served: &Served<'_>,
    req: &SelectionTileRequest<'_>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match tile::serve_selection(engine, req) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(
                %err,
                session = req.session,
                generation = req.generation,
                "kura:// の選択範囲タイルを返せません"
            );
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "application/octet-stream", cache_control, head)
}

/// 画像エディタの確定済みマスクブランチタイル（`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）を生 `Gray8` で返す。
fn edit_mask_response(
    served: &Served<'_>,
    req: &MaskTileRequest<'_>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match tile::serve_mask(engine, req) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(
                %err,
                session = req.session,
                key = req.key,
                "kura:// のマスクタイルを返せません"
            );
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "application/octet-stream", cache_control, head)
}

/// 画像エディタのレイヤーサムネイルタイル（`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）を生 RGBA8 で返す。
fn edit_layer_response(
    served: &Served<'_>,
    req: &LayerTileRequest<'_>,
    cache_control: Option<&str>,
    head: bool,
) -> Response<Vec<u8>> {
    let Some(engine) = served.engine else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let body = match tile::serve_layer(engine, req) {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!(
                %err,
                session = req.session,
                key = req.key,
                "kura:// のレイヤーサムネイルタイルを返せません"
            );
            let code =
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return empty(code);
        }
    };
    bytes_response(body, "application/octet-stream", cache_control, head)
}

/// main への応答すべて（エラーを含む）に、ACAO・ACEH・`CSP: sandbox`・`nosniff` を付ける。
fn decorate(response: &mut Response<Vec<u8>>, origin: &AppOrigin) {
    for (name, value) in response_headers(origin) {
        insert(response, name, value);
    }
}

fn insert(response: &mut Response<Vec<u8>>, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        response.headers_mut().insert(name, value);
    }
}

fn serve_file(
    path: &Path,
    range: Option<&str>,
    cache_control: Option<&str>,
    head: bool,
) -> std::io::Result<Response<Vec<u8>>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let (code, start, count, content_range) = match parse_range(range, len) {
        RangeRequest::Full => (StatusCode::OK, 0, len, None),
        RangeRequest::Partial { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        ),
        RangeRequest::Unsatisfiable => {
            let response = Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Vec::new());
            return Ok(response.unwrap_or_else(|_| empty(StatusCode::RANGE_NOT_SATISFIABLE)));
        }
    };
    // HEAD は長さだけを返し、本体を読まない
    let body = if head {
        Vec::new()
    } else {
        let mut body = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        file.seek(SeekFrom::Start(start))?;
        file.take(count).read_to_end(&mut body)?;
        if body.len() as u64 != count {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "読んでいるあいだにファイルが短くなりました",
            ));
        }
        body
    };
    let mut builder = Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, content_type(path))
        .header(header::CONTENT_LENGTH, count)
        .header(header::ACCEPT_RANGES, "bytes");
    if let Some(content_range) = content_range {
        builder = builder.header(header::CONTENT_RANGE, content_range);
    }
    if let Some(cache_control) = cache_control {
        builder = builder.header(header::CACHE_CONTROL, cache_control);
    }
    Ok(builder
        .body(body)
        .unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR)))
}

fn empty(code: StatusCode) -> Response<Vec<u8>> {
    let mut response = Response::new(Vec::new());
    *response.status_mut() = code;
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_core::serve::MAIN_WEBVIEW;

    const HASH: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    const IMMUTABLE: Option<&str> = Some("public, max-age=31536000, immutable");

    fn header_of(r: &Response<Vec<u8>>, name: &str) -> Option<String> {
        r.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    fn release() -> AppOrigin {
        AppOrigin::new(false, Some("http://localhost:1430/"))
    }

    fn request(method: &str, path: &str, headers: &[(&str, &str)]) -> Request<Vec<u8>> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("kura://localhost{path}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Vec::new()).unwrap()
    }

    /// 応答の場合：名前・ライブラリ・要求・期待する状態。
    type Case<'a> = (
        &'static str,
        Option<&'a Layout>,
        Request<Vec<u8>>,
        StatusCode,
    );

    /// main への応答に付くヘッダを確認する。
    fn assert_decorated(r: &Response<Vec<u8>>, origin: &AppOrigin, what: &str) {
        assert_eq!(
            header_of(r, "access-control-allow-origin").as_deref(),
            Some(origin.as_str()),
            "{what}"
        );
        assert_eq!(
            header_of(r, "access-control-expose-headers").as_deref(),
            Some("Content-Range, Accept-Ranges, Content-Length, X-Kura-Mesh-Version"),
            "{what}"
        );
        assert_eq!(
            header_of(r, "content-security-policy").as_deref(),
            Some("sandbox"),
            "{what}"
        );
        assert_eq!(
            header_of(r, "x-content-type-options").as_deref(),
            Some("nosniff"),
            "{what}"
        );
    }

    /// ライブラリの形のフォルダに、内容 `0123456789` の mp4 と小さいサムネイルを置く。
    fn library() -> (tempfile::TempDir, Layout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let hash = kura_core::library::parse_hex32(HASH).unwrap();
        let file = layout.content_path(&hash, "mp4");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"0123456789").unwrap();
        let thumb = layout.thumb_path(HASH, kura_core::library::ThumbSize::Small);
        std::fs::create_dir_all(thumb.parent().unwrap()).unwrap();
        std::fs::write(&thumb, b"jpg").unwrap();
        (dir, layout)
    }

    #[test]
    fn serves_full_partial_and_unsatisfiable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        std::fs::write(&path, b"0123456789").unwrap();

        let full = serve_file(&path, None, None, false).unwrap();
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.body(), b"0123456789");
        assert_eq!(
            header_of(&full, "content-type").as_deref(),
            Some("video/mp4")
        );
        assert_eq!(header_of(&full, "accept-ranges").as_deref(), Some("bytes"));
        assert_eq!(header_of(&full, "cache-control"), None);

        let part = serve_file(&path, Some("bytes=2-5"), None, false).unwrap();
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.body(), b"2345");
        assert_eq!(
            header_of(&part, "content-range").as_deref(),
            Some("bytes 2-5/10")
        );
        assert_eq!(header_of(&part, "content-length").as_deref(), Some("4"));

        let tail = serve_file(&path, Some("bytes=7-"), None, false).unwrap();
        assert_eq!(tail.body(), b"789");

        let bad = serve_file(&path, Some("bytes=20-"), None, false).unwrap();
        assert_eq!(bad.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            header_of(&bad, "content-range").as_deref(),
            Some("bytes */10")
        );
    }

    #[test]
    fn head_returns_the_length_without_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        std::fs::write(&path, b"0123456789").unwrap();
        let head = serve_file(&path, None, None, true).unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(header_of(&head, "content-length").as_deref(), Some("10"));
        let part = serve_file(&path, Some("bytes=-3"), None, true).unwrap();
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert!(part.body().is_empty());
        assert_eq!(header_of(&part, "content-length").as_deref(), Some("3"));
        assert_eq!(
            header_of(&part, "content-range").as_deref(),
            Some("bytes 7-9/10")
        );
    }

    #[test]
    fn thumbnails_are_cached_forever() {
        let (_dir, layout) = library();
        let served = Served {
            layout: &layout,
            engine: None,
            db: None,
        };
        let r = answer(
            Some(&served),
            &format!("/thumb/{HASH}/s"),
            None,
            None,
            false,
        );
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(header_of(&r, "content-type").as_deref(), Some("image/jpeg"));
        assert_eq!(header_of(&r, "cache-control").as_deref(), IMMUTABLE);
    }

    #[test]
    fn every_main_response_carries_cors_and_sandbox() {
        let (_dir, layout) = library();
        let origin = release();
        let file = format!("/file/{HASH}");
        let cases: Vec<Case<'_>> = vec![
            (
                "200",
                Some(&layout),
                request("GET", &file, &[]),
                StatusCode::OK,
            ),
            (
                "206",
                Some(&layout),
                request("GET", &file, &[("Range", "bytes=0-1")]),
                StatusCode::PARTIAL_CONTENT,
            ),
            (
                "416",
                Some(&layout),
                request("GET", &file, &[("Range", "bytes=99-")]),
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (
                "404（ない内容）",
                Some(&layout),
                request("GET", &format!("/file/{}", "0".repeat(64)), &[]),
                StatusCode::NOT_FOUND,
            ),
            (
                "404（経路の外）",
                Some(&layout),
                request("GET", "/nope", &[]),
                StatusCode::NOT_FOUND,
            ),
            (
                "404（波形はまだ）",
                Some(&layout),
                request("GET", &format!("/peaks/{HASH}"), &[]),
                StatusCode::NOT_FOUND,
            ),
            (
                "503",
                None,
                request("GET", &file, &[]),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ];
        for (what, layout, req, status) in cases {
            let served = layout.map(|layout| Served {
                layout,
                engine: None,
                db: None,
            });
            let r = reply(served.as_ref(), &req, &origin, false);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }

        // 500：読めないファイル（権限を外す）
        use std::os::unix::fs::PermissionsExt;
        let hash = kura_core::library::parse_hex32(HASH).unwrap();
        let path = layout.content_path(&hash, "mp4");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let served = Served {
            layout: &layout,
            engine: None,
            db: None,
        };
        let r = reply(Some(&served), &request("GET", &file, &[]), &origin, false);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_decorated(&r, &origin, "500");
    }

    /// 予算を決められるダミーのファクトリ（固定の段だけのコーデックセット）。
    struct Factory;

    impl kura_core::edit::EngineFactory for Factory {
        fn runtime_config(&self) -> kura_core::edit::RuntimeConfig {
            kura_core::edit::RuntimeConfig {
                cores: Some(2),
                budget: Some(64 << 20),
                ..kura_core::edit::RuntimeConfig::default()
            }
        }

        fn codecs(&self, _work_dir: &std::path::Path) -> kura_core::edit::CodecSet {
            kura_core::edit::CodecSet::pinned()
        }
    }

    /// files/ に 1,000 フレーム・8kHz・モノラルの WAV を置く（ハッシュ `cd…`）。
    fn place_wav(layout: &Layout) -> String {
        use kura_core::asset::pcm::{KuraChunk, SampleFormat, write_wav};
        let hash = "cd".repeat(32);
        let samples: Vec<f32> = (0..1_000).map(|i| (i % 100) as f32 / 32_768.0).collect();
        let bytes = write_wav(
            &[&samples],
            8_000,
            SampleFormat::I16,
            &KuraChunk {
                start: 0,
                total: 1_000,
                loop_range: None,
                decoder: "",
            },
        )
        .unwrap();
        let path = layout.content_path(&kura_core::library::parse_hex32(&hash).unwrap(), "wav");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        hash
    }

    /// 試聴の PCM はその場で WAV にして返す（no-store）。範囲の外は 416、エンジンがなければ 503、音声がなければ 404。
    /// 波形のレベルとストリップは作ってあれば immutable で返す。どの応答にも 4 つのヘッダ。
    #[test]
    fn pcm_peaks_and_anim_are_served_and_errors_carry_the_headers() {
        let (_dir, layout) = library();
        let origin = release();
        let engine = Arc::new(kura_core::edit::EngineServices::new(
            Arc::new(Factory),
            layout.staging_dir(),
        ));
        let with = Served {
            layout: &layout,
            engine: Some(&engine),
            db: None,
        };
        let without = Served {
            layout: &layout,
            engine: None,
            db: None,
        };
        let audio = place_wav(&layout);
        let get = |served: &Served<'_>, path: String| {
            reply(Some(served), &request("GET", &path, &[]), &origin, false)
        };

        let ok = get(&with, format!("/pcm/{audio}/10-20"));
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(header_of(&ok, "content-type").as_deref(), Some("audio/wav"));
        assert_eq!(header_of(&ok, "cache-control").as_deref(), Some("no-store"));
        assert_eq!(
            header_of(&ok, "content-length"),
            Some(ok.body().len().to_string())
        );
        assert_eq!(&ok.body()[0..4], b"RIFF");
        assert_decorated(&ok, &origin, "pcm 200");
        let head = reply(
            Some(&with),
            &request("HEAD", &format!("/pcm/{audio}/10-20"), &[]),
            &origin,
            true,
        );
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(
            header_of(&head, "content-length"),
            Some(ok.body().len().to_string())
        );

        for (what, served, path, status) in [
            (
                "416（音声の外）",
                &with,
                format!("/pcm/{audio}/990-1001"),
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (
                "503（エンジンなし）",
                &without,
                format!("/pcm/{audio}/0-1"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "404（音声でない）",
                &with,
                format!("/pcm/{HASH}/0-1"),
                StatusCode::NOT_FOUND,
            ),
            (
                "404（波形はまだ）",
                &with,
                format!("/peaks/{HASH}"),
                StatusCode::NOT_FOUND,
            ),
            (
                "404（ストリップはまだ）",
                &with,
                format!("/anim/{HASH}/1"),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let r = get(served, path);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }

        for (path, file) in [
            (format!("/peaks/{HASH}"), layout.peaks_path(HASH)),
            (format!("/anim/{HASH}/1"), layout.anim_path(HASH)),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"made").unwrap();
            let r = get(&with, path.clone());
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert_eq!(r.body(), b"made");
            assert_eq!(
                header_of(&r, "cache-control").as_deref(),
                IMMUTABLE,
                "{path}"
            );
            assert_decorated(&r, &origin, &path);
        }
    }

    /// グリッドの実波形（/wave）：レベルのファイルがあれば棒の PNG（image/png・immutable）。レベルのファイルがない・形のバージョンが違えば
    /// 404、壊れていれば 500、エンジンがなければ 503。どの応答にも 4 つのヘッダ。main でない WebView は受け付けで 403。
    #[test]
    fn wave_is_drawn_from_the_peaks_file() {
        use kura_engine::analysis::audio::peaks::{PeakLevel, Peaks};
        use kura_engine::analysis::output::AnalysisOutput;

        let (_dir, layout) = library();
        let origin = release();
        let engine = Arc::new(kura_core::edit::EngineServices::new(
            Arc::new(Factory),
            layout.staging_dir(),
        ));
        let with = Served {
            layout: &layout,
            engine: Some(&engine),
            db: None,
        };
        let without = Served {
            layout: &layout,
            engine: None,
            db: None,
        };
        let get = |served: &Served<'_>, path: String| {
            reply(Some(served), &request("GET", &path, &[]), &origin, false)
        };
        let path = format!("/wave/{HASH}/1");
        let missing = get(&with, path.clone());
        assert_eq!(
            missing.status(),
            StatusCode::NOT_FOUND,
            "レベルのファイルはまだ"
        );
        assert_decorated(&missing, &origin, "wave 404");

        // 60 ビン・モノラルのレベル（65,536 フレーム/ビン）
        let peaks = Peaks {
            rate: 44_100,
            channels: 1,
            frames: 60 * 65_536,
            levels: vec![PeakLevel {
                bin: 65_536,
                data: (0..60).flat_map(|k| [-(k * 500), k * 400]).collect(),
            }],
        };
        let file = layout.peaks_path(HASH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, peaks.to_canonical().unwrap()).unwrap();

        let ok = get(&with, path.clone());
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(header_of(&ok, "content-type").as_deref(), Some("image/png"));
        assert_eq!(header_of(&ok, "cache-control").as_deref(), IMMUTABLE);
        assert_eq!(
            header_of(&ok, "content-length"),
            Some(ok.body().len().to_string())
        );
        assert_eq!(&ok.body()[..4], b"\x89PNG");
        assert_decorated(&ok, &origin, "wave 200");
        let head = reply(Some(&with), &request("HEAD", &path, &[]), &origin, true);
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(
            header_of(&head, "content-length"),
            Some(ok.body().len().to_string())
        );

        for (what, served, path, status) in [
            (
                "404（形のバージョンが違う）",
                &with,
                format!("/wave/{HASH}/2"),
                StatusCode::NOT_FOUND,
            ),
            (
                "404（読めない綴り）",
                &with,
                format!("/wave/{HASH}/1.png"),
                StatusCode::NOT_FOUND,
            ),
            (
                "503（エンジンなし）",
                &without,
                path.clone(),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let r = get(served, path);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }
        std::fs::write(&file, b"kurapeak").unwrap();
        let broken = get(&with, path.clone());
        assert_eq!(broken.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_decorated(&broken, &origin, "wave 500");
        // main でない WebView は受け付けで拒否する
        let Gate::Done(r) = gate("capture-browser", &request("GET", &path, &[]), &origin) else {
            panic!("ほかの WebView の /wave を受け付けました");
        };
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }

    /// エディタのタイル（/edit）：開いたエディタが表示した rev・レベルの有効なタイルは 200（RGBA8 の行と PNG。immutable）、古い
    /// rev・違うレベル・範囲の外・未知のセッション・読めない綴りは 404、エンジンがなければ 503。どの応答にも 4 つのヘッダ。
    /// main でない WebView は受け付けで 403（ファイルにもエディタにも触らない）。
    #[test]
    fn edit_tiles_are_served_from_the_open_editor() {
        use kura_core::import::{ImportInput, ImportOptions, start_import};
        use kura_editor_runtime as editor;
        use kura_editor_runtime::{EditorEnv, OpenRequest, Viewport};
        use kura_engine::testgen::InputGen;
        use kura_engine::value::PixelFormat;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let value = InputGen::Noise {
            w: 300,
            h: 260,
            fmt: PixelFormat::Rgba8,
            seed: 1,
        }
        .generate()
        .unwrap();
        let png = kura_core::edit::CodecSet::pinned()
            .encode_bytes(
                &value,
                "png",
                &serde_json::json!({}),
                &kura_engine::NoMonitor,
            )
            .unwrap()
            .0;
        std::fs::write(src.join("a.png"), png).unwrap();
        let services = kura_core::library::Services::new(Arc::new(kura_core::media::NoBackend))
            .with_engine(Arc::new(Factory));
        let session = kura_core::library::LibrarySession::create(
            &dir.path().join("L"),
            Arc::new(|_| {}),
            services,
        )
        .unwrap();
        start_import(
            session.jobs(),
            &ImportInput {
                paths: vec![src],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        session.wait_ready();
        assert!(session.jobs().wait_idle(std::time::Duration::from_secs(60)));
        assert_eq!(session.info().unwrap().item_count, 1);
        let env = EditorEnv::of(&session).unwrap();
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id: 1,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap();
        let (s, rev) = (opened.session.clone(), opened.outcome.status.rev);
        let origin = release();
        let with = Served {
            layout: session.library().layout(),
            engine: session.engine(),
            db: Some(session.library().db()),
        };
        let get = |served: &Served<'_>, path: String| {
            reply(Some(served), &request("GET", &path, &[]), &origin, false)
        };

        let raw = get(&with, format!("/edit/{s}/{rev}/0/0/1/1"));
        assert_eq!(raw.status(), StatusCode::OK);
        assert_eq!(raw.body().len(), 44 * 4 * 4);
        assert_eq!(
            header_of(&raw, "content-type").as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(header_of(&raw, "cache-control").as_deref(), IMMUTABLE);
        assert_decorated(&raw, &origin, "edit 200");
        let png = get(&with, format!("/edit/{s}/{rev}/0/0/0/0.png"));
        assert_eq!(png.status(), StatusCode::OK);
        assert_eq!(
            header_of(&png, "content-type").as_deref(),
            Some("image/png")
        );
        assert_eq!(&png.body()[..4], b"\x89PNG");
        assert_eq!(header_of(&png, "cache-control").as_deref(), IMMUTABLE);
        let head = reply(
            Some(&with),
            &request("HEAD", &format!("/edit/{s}/{rev}/0/0/1/1.rgba"), &[]),
            &origin,
            true,
        );
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(
            header_of(&head, "content-length"),
            Some((44 * 4 * 4).to_string())
        );

        let without = Served {
            layout: session.library().layout(),
            engine: None,
            db: Some(session.library().db()),
        };
        for (what, served, path, status) in [
            (
                "古い rev",
                &with,
                format!("/edit/{s}/{}/0/0/0/0", rev + 1),
                StatusCode::NOT_FOUND,
            ),
            (
                "違うレベル",
                &with,
                format!("/edit/{s}/{rev}/1/0/0/0"),
                StatusCode::NOT_FOUND,
            ),
            (
                "範囲の外",
                &with,
                format!("/edit/{s}/{rev}/0/0/9/9"),
                StatusCode::NOT_FOUND,
            ),
            (
                "未知のセッション",
                &with,
                format!("/edit/abc/{rev}/0/0/0/0"),
                StatusCode::NOT_FOUND,
            ),
            (
                "読めない綴り",
                &with,
                format!("/edit/{s}/{rev}/0/0/0/0.gif"),
                StatusCode::NOT_FOUND,
            ),
            (
                "エンジンなし",
                &without,
                format!("/edit/{s}/{rev}/0/0/0/0"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let r = get(served, path);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }
        // main でない WebView は受け付けで拒否する
        let req = request("GET", &format!("/edit/{s}/{rev}/0/0/0/0"), &[]);
        let Gate::Done(r) = gate("capture-browser", &req, &origin) else {
            panic!("ほかの WebView の /edit を受け付けました");
        };
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // 閉じると 404
        editor::close(session.engine().unwrap(), &s);
        let r = get(&with, format!("/edit/{s}/{rev}/0/0/0/0"));
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        session.close();
    }

    /// 音声のエディタの PCM（M13 段 4。/edit/{s}/{rev}/pcm・/edit/{s}/input/pcm）：公開した rev の区間は 200（audio/wav・
    /// no-store）、古い rev・未知のセッションは 404、範囲の外は 416、エンジンがなければ 503、閉じると 404。どの応答にも
    /// 4 つのヘッダ。main でない WebView は受け付けで 403。
    #[test]
    fn edit_audio_routes_are_served_from_the_open_editor() {
        use kura_core::import::{ImportInput, ImportOptions, start_import};
        use kura_editor_runtime as editor;
        use kura_editor_runtime::{EditorEnv, OpenRequest, Step, ViewInfo, ViewOutcome, Viewport};
        use kura_engine::session::{CommitMode, Edit};
        use kura_engine::testgen::InputGen;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let value = InputGen::AudioNoise {
            rate: 8_000,
            channels: 2,
            frames: 70_000,
            seed: 1,
        }
        .generate()
        .unwrap();
        let wav = kura_core::edit::CodecSet::pinned()
            .encode_bytes(
                &value,
                "wav",
                &serde_json::json!({}),
                &kura_engine::NoMonitor,
            )
            .unwrap()
            .0;
        std::fs::write(src.join("a.wav"), wav).unwrap();
        let services = kura_core::library::Services::new(Arc::new(kura_core::media::NoBackend))
            .with_engine(Arc::new(Factory));
        let session = kura_core::library::LibrarySession::create(
            &dir.path().join("L"),
            Arc::new(|_| {}),
            services,
        )
        .unwrap();
        start_import(
            session.jobs(),
            &ImportInput {
                paths: vec![src],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        session.wait_ready();
        assert!(session.jobs().wait_idle(std::time::Duration::from_secs(60)));
        let env = EditorEnv::of(&session).unwrap();
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id: 1,
                viewport: Viewport::audio_idle(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap();
        let s = opened.session.clone();
        let out = editor::step(
            &env,
            &s,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "audio.gain".into(),
                    v: 1,
                    params: serde_json::json!({ "db": -3.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &Viewport::audio_idle(),
        )
        .unwrap();
        let rev = out.status.rev;
        // 波形のレベルの URL の番号はレベルの世代（表示の情報の peaks.rev。文書の rev ではない）
        let generation = match &out.view {
            ViewOutcome::Shown(ViewInfo::Audio(info)) => info.peaks.rev.unwrap(),
            other => panic!("音声を表示できませんでした: {other:?}"),
        };
        let origin = release();
        let with = Served {
            layout: session.library().layout(),
            engine: session.engine(),
            db: Some(session.library().db()),
        };
        let get = |served: &Served<'_>, path: String| {
            reply(Some(served), &request("GET", &path, &[]), &origin, false)
        };
        for path in [
            format!("/edit/{s}/{rev}/pcm/0-65536"),
            format!("/edit/{s}/{rev}/pcm/65536-70000"),
            format!("/edit/{s}/input/pcm/5-9"),
        ] {
            let r = get(&with, path.clone());
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert_eq!(header_of(&r, "content-type").as_deref(), Some("audio/wav"));
            assert_eq!(header_of(&r, "cache-control").as_deref(), Some("no-store"));
            assert_eq!(&r.body()[..4], b"RIFF");
            assert_decorated(&r, &origin, &path);
        }
        // 波形のレベルのタイル（immutable）
        let peaks = get(&with, format!("/edit/{s}/{generation}/peaks/256/0"));
        assert_eq!(peaks.status(), StatusCode::OK);
        assert_eq!(&peaks.body()[..4], b"kpt1");
        assert_eq!(
            header_of(&peaks, "content-type").as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(header_of(&peaks, "cache-control").as_deref(), IMMUTABLE);
        assert_decorated(&peaks, &origin, "peaks");
        for (path, status) in [
            (
                format!("/edit/{s}/{generation}/peaks/256/9"),
                StatusCode::NOT_FOUND,
            ),
            (
                format!("/edit/{s}/{}/peaks/256/0", generation + 1),
                StatusCode::NOT_FOUND,
            ),
        ] {
            assert_eq!(get(&with, path.clone()).status(), status, "{path}");
        }
        // スペクトルのタイル（M17 段 4。immutable）：表示の要求の spec で作ったものだけ
        let spec_vp = Viewport::Audio(editor::AudioViewport {
            spec: vec![editor::audio::spec::SpecRequest {
                node: None,
                side: editor::audio::spec::SpecSide::Output,
                channel: kura_engine::audio::spec::SpecChannel::Sum,
                spans: vec![(0, 70_000)],
            }],
            work: false,
            ..editor::AudioViewport::idle()
        });
        let out = editor::view(&env, &s, &spec_vp).unwrap();
        let key = match &out.view {
            ViewOutcome::Shown(ViewInfo::Audio(info)) => {
                assert_eq!(info.spec[0].ready, vec![(0, 2)], "{:?}", info.spec[0]);
                info.spec[0].key.clone()
            }
            other => panic!("音声を表示できませんでした: {other:?}"),
        };
        let tile = get(&with, format!("/edit/{s}/spec/{key}/sum/0/1"));
        assert_eq!(tile.status(), StatusCode::OK);
        assert_eq!(&tile.body()[..4], b"kst1");
        assert_eq!(
            header_of(&tile, "content-type").as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(header_of(&tile, "cache-control").as_deref(), IMMUTABLE);
        assert_decorated(&tile, &origin, "spec");
        let spec_head = reply(
            Some(&with),
            &request("HEAD", &format!("/edit/{s}/spec/{key}/sum/0/0"), &[]),
            &origin,
            true,
        );
        assert_eq!(spec_head.status(), StatusCode::OK);
        assert!(spec_head.body().is_empty());
        for path in [
            format!("/edit/{s}/spec/{key}/sum/0/2"),
            format!("/edit/{s}/spec/{key}/0/0/0"),
            format!("/edit/{s}/spec/{}/sum/0/0", "0".repeat(32)),
            format!("/edit/abc/spec/{key}/sum/0/0"),
            format!("/edit/{s}/spec/{key}/sum/0/00"),
            format!("/edit/{s}/spec/{key}/sum/00/0"),
            // レベルの入らない古い形
            format!("/edit/{s}/spec/{key}/sum/0"),
        ] {
            assert_eq!(
                get(&with, path.clone()).status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        let no_engine = Served {
            layout: session.library().layout(),
            engine: None,
            db: Some(session.library().db()),
        };
        assert_eq!(
            get(&no_engine, format!("/edit/{s}/spec/{key}/sum/0/0")).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let head = reply(
            Some(&with),
            &request("HEAD", &format!("/edit/{s}/{rev}/pcm/0-10"), &[]),
            &origin,
            true,
        );
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        let without = Served {
            layout: session.library().layout(),
            engine: None,
            db: Some(session.library().db()),
        };
        for (what, served, path, status) in [
            (
                "古い rev",
                &with,
                format!("/edit/{s}/{}/pcm/0-10", rev + 1),
                StatusCode::NOT_FOUND,
            ),
            (
                "範囲の外",
                &with,
                format!("/edit/{s}/{rev}/pcm/0-70001"),
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (
                "元の範囲の外",
                &with,
                format!("/edit/{s}/input/pcm/69999-70001"),
                StatusCode::RANGE_NOT_SATISFIABLE,
            ),
            (
                "未知のセッション",
                &with,
                format!("/edit/abc/{rev}/pcm/0-10"),
                StatusCode::NOT_FOUND,
            ),
            (
                "エンジンなし",
                &without,
                format!("/edit/{s}/{rev}/pcm/0-10"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "エンジンなし（元）",
                &without,
                format!("/edit/{s}/input/pcm/0-10"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let r = get(served, path);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }
        let req = request("GET", &format!("/edit/{s}/{rev}/pcm/0-10"), &[]);
        let Gate::Done(r) = gate("capture-browser", &req, &origin) else {
            panic!("ほかの WebView の /edit を受け付けました");
        };
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        editor::close(session.engine().unwrap(), &s);
        for path in [
            format!("/edit/{s}/{rev}/pcm/0-10"),
            format!("/edit/{s}/input/pcm/0-10"),
        ] {
            assert_eq!(get(&with, path).status(), StatusCode::NOT_FOUND);
        }
        session.close();
    }

    #[test]
    fn rejects_other_webviews_before_touching_files() {
        let origin = release();
        for label in ["capture-browser", "Main", ""] {
            let req = request("GET", &format!("/file/{HASH}"), &[]);
            let Gate::Done(r) = gate(label, &req, &origin) else {
                panic!("{label} を受け付けました");
            };
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{label}");
            // ほかの WebView には CORS のヘッダを返さない
            assert_eq!(header_of(&r, "access-control-allow-origin"), None);
            assert!(r.body().is_empty());
        }
    }

    #[test]
    fn answers_only_get_head_and_options() {
        let origin = release();
        let path = format!("/file/{HASH}");
        let with_origin = [("Origin", origin.as_str())];
        assert!(matches!(
            gate(MAIN_WEBVIEW, &request("GET", &path, &with_origin), &origin),
            Gate::Serve { head: false }
        ));
        assert!(matches!(
            gate(MAIN_WEBVIEW, &request("HEAD", &path, &[]), &origin),
            Gate::Serve { head: true }
        ));

        let Gate::Done(pre) = gate(
            MAIN_WEBVIEW,
            &request("OPTIONS", &path, &with_origin),
            &origin,
        ) else {
            panic!("OPTIONS を読もうとしました");
        };
        assert_eq!(pre.status(), StatusCode::NO_CONTENT);
        assert_decorated(&pre, &origin, "204");
        assert_eq!(
            header_of(&pre, "access-control-allow-methods").as_deref(),
            Some("GET, HEAD, OPTIONS")
        );
        assert_eq!(
            header_of(&pre, "access-control-allow-headers").as_deref(),
            Some("Range")
        );

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let Gate::Done(r) = gate(MAIN_WEBVIEW, &request(method, &path, &with_origin), &origin)
            else {
                panic!("{method} を受け付けました");
            };
            assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(
                header_of(&r, "allow").as_deref(),
                Some("GET, HEAD, OPTIONS")
            );
            // 状態を fetch で読めるように CORS のヘッダを付ける
            assert_decorated(&r, &origin, method);
        }
    }

    #[test]
    fn rejects_foreign_origin_from_main() {
        let origin = AppOrigin::new(true, Some("http://localhost:1430/"));
        let path = format!("/file/{HASH}");
        // Origin なし（crossorigin のない <img>・<audio>）は受ける
        assert!(matches!(
            gate(MAIN_WEBVIEW, &request("GET", &path, &[]), &origin),
            Gate::Serve { .. }
        ));
        let mut odd = request("GET", &path, &[]);
        odd.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_bytes(b"http://localhost:1430\xff").unwrap(),
        );
        for req in [
            request("GET", &path, &[("Origin", "null")]),
            request("GET", &path, &[("Origin", "tauri://localhost")]),
            request("GET", &path, &[("Origin", "https://example.com")]),
            odd,
        ] {
            let Gate::Done(r) = gate(MAIN_WEBVIEW, &req, &origin) else {
                panic!("よその Origin を受け付けました");
            };
            assert_eq!(r.status(), StatusCode::FORBIDDEN);
            assert_decorated(&r, &origin, "403");
        }
    }

    #[test]
    fn acao_is_never_wildcard() {
        let (_dir, layout) = library();
        let served = Served {
            layout: &layout,
            engine: None,
            db: None,
        };
        for origin in [
            release(),
            AppOrigin::new(true, Some("http://localhost:1430/")),
            AppOrigin::new(true, Some("*")),
        ] {
            let r = reply(
                Some(&served),
                &request("GET", &format!("/file/{HASH}"), &[]),
                &origin,
                false,
            );
            let acao = header_of(&r, "access-control-allow-origin").unwrap();
            assert!(!acao.contains('*'), "{acao}");
            assert!(acao == "tauri://localhost" || acao == "http://localhost:1430");
        }
    }

    #[test]
    fn csp_allows_kura_for_fetch_and_fonts() {
        // Tauri が読むのと同じ型で読む（文字列の CSP がそのまま使われること）
        let config: tauri::utils::config::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = config
            .app
            .security
            .csp
            .expect("CSP がありません")
            .to_string();
        assert_eq!(
            kura_core::serve::csp_problems(&csp),
            Vec::<String>::new(),
            "{csp}"
        );
        for needed in [
            "connect-src 'self' ipc: http://ipc.localhost kura:",
            "font-src 'self' kura:",
            "object-src 'none'",
            "frame-src 'none'",
        ] {
            assert!(csp.contains(needed), "{needed}: {csp}");
        }
    }

    /// 選択範囲マスクタイル（`/edit/{s}/selection/{gen}/{level}/{tx}/{ty}`）と確定マスクブランチタイル（`/edit/{s}/mask/{key}/{level}/{tx}/{ty}`）：
    /// 非空タイルは 200（`application/octet-stream`・`immutable`・§4.1 の 4 ヘッダ・HEAD 対応）、`Tile::Zero`・古い世代・範囲外・
    /// 未知セッション・閉鎖後は 404、エンジンなしは 503、main 以外の WebView は 403。
    #[test]
    fn edit_selection_and_mask_tiles_are_served_immutable_and_404_on_zero_or_stale() {
        use kura_core::import::{ImportInput, ImportOptions, start_import};
        use kura_editor_runtime as editor;
        use kura_editor_runtime::{
            EditorEnv, ImageViewport, MaskViewOutcome, OpenRequest, SelectionCombineMode,
            SelectionOp, SelectionOpOutcome, Step, Viewport,
        };
        use kura_engine::geom::FixedRect;
        use kura_engine::ops::mask::shape::{FillRule, ShapeKind};
        use kura_engine::testgen::InputGen;
        use kura_engine::value::PixelFormat;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let img = InputGen::PixelSprite {
            w: 320,
            h: 320,
            fmt: PixelFormat::Rgba8,
            seed: 42,
        }
        .generate()
        .unwrap();
        let png = kura_core::edit::CodecSet::pinned()
            .encode_bytes(&img, "png", &serde_json::json!({}), &kura_engine::NoMonitor)
            .unwrap()
            .0;
        std::fs::write(src.join("a.png"), png).unwrap();

        let services = kura_core::library::Services::new(Arc::new(kura_core::media::NoBackend))
            .with_engine(Arc::new(Factory));
        let session = kura_core::library::LibrarySession::create(
            &dir.path().join("L"),
            Arc::new(|_| {}),
            services,
        )
        .unwrap();
        start_import(
            session.jobs(),
            &ImportInput {
                paths: vec![src.join("a.png")],
                options: ImportOptions::default(),
            },
        )
        .unwrap();
        assert!(session.jobs().wait_idle(std::time::Duration::from_secs(30)));
        let item_id: i64 = session
            .library()
            .db()
            .read(|c| {
                c.query_row("SELECT id FROM items LIMIT 1", [], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();

        let env = EditorEnv::of(&session).unwrap();
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .unwrap();
        let s = opened.session;

        // 左上タイル (0,0) のみ矩形選択 → (1,0) は Tile::Zero
        let sel = match editor::selection_op(
            &env,
            &s,
            SelectionOp::Shape {
                kind: ShapeKind::Rect,
                rect: FixedRect {
                    x: 10 * 256,
                    y: 20 * 256,
                    w: 40 * 256,
                    h: 30 * 256,
                },
                path: Vec::new(),
                fill_rule: FillRule::Nonzero,
                antialias: true,
                combine: SelectionCombineMode::Replace,
                preview: false,
            },
            &ImageViewport::whole(),
        )
        .unwrap()
        {
            SelectionOpOutcome::Shown(v) => *v,
            other => panic!("unexpected: {other:?}"),
        };
        let g = sel.generation;

        let origin = release();
        let with = Served {
            layout: session.library().layout(),
            engine: session.engine(),
            db: Some(session.library().db()),
        };
        let without = Served {
            layout: session.library().layout(),
            engine: None,
            db: Some(session.library().db()),
        };
        let get = |served: &Served<'_>, path: String| {
            reply(Some(served), &request("GET", &path, &[]), &origin, false)
        };

        // 200 GET（生 Gray8 64 KiB + immutable + 4 ヘッダ）
        let ok = get(&with, format!("/edit/{s}/selection/{g}/0/0/0"));
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            ok.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            ok.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_decorated(&ok, &origin, "selection 200");
        assert_eq!(ok.body().len(), 256 * 256);
        assert_eq!(ok.body()[20 * 256 + 10], 255);
        assert_eq!(ok.body()[0], 0);

        // 200 HEAD（本文空・Content-Length 正確）
        let head = reply(
            Some(&with),
            &request("HEAD", &format!("/edit/{s}/selection/{g}/0/0/0"), &[]),
            &origin,
            true,
        );
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(head.headers().get(header::CONTENT_LENGTH).unwrap(), "65536");
        assert_decorated(&head, &origin, "selection HEAD");

        // 404 / 503 境界
        for (what, served, path, status) in [
            (
                "Tile::Zero 空タイル",
                &with,
                format!("/edit/{s}/selection/{g}/0/1/0"),
                StatusCode::NOT_FOUND,
            ),
            (
                "古い世代",
                &with,
                format!("/edit/{s}/selection/{}/0/0/0", g + 1),
                StatusCode::NOT_FOUND,
            ),
            (
                "違うレベル",
                &with,
                format!("/edit/{s}/selection/{g}/1/0/0"),
                StatusCode::NOT_FOUND,
            ),
            (
                "範囲外タイル",
                &with,
                format!("/edit/{s}/selection/{g}/0/9/9"),
                StatusCode::NOT_FOUND,
            ),
            (
                "未知セッション",
                &with,
                format!("/edit/deadbeef/selection/{g}/0/0/0"),
                StatusCode::NOT_FOUND,
            ),
            (
                "エンジンなし",
                &without,
                format!("/edit/{s}/selection/{g}/0/0/0"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let r = get(served, path);
            assert_eq!(r.status(), status, "{what}");
            assert_decorated(&r, &origin, what);
        }

        // main でない WebView は 403
        let req = request("GET", &format!("/edit/{s}/selection/{g}/0/0/0"), &[]);
        let Gate::Done(r) = gate("other-webview", &req, &origin) else {
            panic!("main 以外の WebView の /edit/selection を受け付けました");
        };
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // 選択を適用して確定マスクブランチの /edit/{s}/mask/{key}/{level}/{tx}/{ty} も検証
        let applied = editor::step(
            &env,
            &s,
            vec![Step::ApplySelectionAdjust {
                op: "adjust.exposure".into(),
                v: 1,
                params: serde_json::json!({ "ev": 0.5 }),
                at: None,
            }],
            &Viewport::whole(),
        )
        .unwrap();
        let blend_id = applied.created[0];
        let mv = match editor::mask_view(&env, &s, blend_id, &ImageViewport::whole()).unwrap() {
            MaskViewOutcome::Shown(v) => *v,
            other => panic!("mask_view failed: {other:?}"),
        };
        let mask_ok = get(&with, format!("/edit/{s}/mask/{}/0/0/0", mv.key));
        assert_eq!(mask_ok.status(), StatusCode::OK);
        assert_eq!(
            mask_ok.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(mask_ok.body().len(), 256 * 256);
        assert_eq!(
            get(&with, format!("/edit/{s}/mask/{}/0/1/0", mv.key)).status(),
            StatusCode::NOT_FOUND
        );

        // M22 段 2：画素レイヤーを作成し、レイヤーサムネイル /edit/{s}/layer/{key}/{level}/{tx}/{ty} を検証
        let added = editor::step(
            &env,
            &s,
            vec![Step::AddPixelLayer {
                target: kura_editor_runtime::ChainTarget::Root,
                at: None,
                name: Some("前景".into()),
            }],
            &Viewport::whole(),
        )
        .unwrap();
        let pixel_layer = added.created[0];
        let stroke = serde_json::to_value(kura_engine::paint::PaintAction::Stroke {
            tool: kura_engine::paint::Tool::Pen,
            color: Some(kura_engine::paint::PaintColor::Rgba([255, 40, 20, 255])),
            blend: kura_engine::paint::Blend::Replace,
            brush: kura_engine::paint::Brush {
                shape: kura_engine::paint::BrushShape::Square,
                size: 16,
            },
            pixel_perfect: false,
            frame: 0,
            points: kura_engine::paint::PointList(vec![
                kura_engine::geom::IPoint { x: 16, y: 16 },
                kura_engine::geom::IPoint { x: 48, y: 48 },
            ]),
        })
        .unwrap();
        let painted = editor::step(
            &env,
            &s,
            vec![Step::Paint {
                actions: vec![stroke],
                target: kura_editor_runtime::PaintTarget::Layer(pixel_layer),
            }],
            &Viewport::whole(),
        )
        .unwrap();
        assert_eq!(painted.rejected, None);
        let thumb = match editor::layer_thumb(&env, &s, pixel_layer).unwrap() {
            kura_editor_runtime::LayerThumbOutcome::Shown(v) => *v,
            other => panic!("layer_thumb failed: {other:?}"),
        };
        assert!(!thumb.empty);
        assert!(!thumb.tiles.is_empty());
        let [tx, ty] = thumb.tiles[0];
        let layer_path = format!("/edit/{s}/layer/{}/{}/{tx}/{ty}", thumb.key, thumb.level);
        let layer_ok = get(&with, layer_path.clone());
        assert_eq!(layer_ok.status(), StatusCode::OK);
        assert_eq!(
            layer_ok.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            layer_ok.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_decorated(&layer_ok, &origin, "layer thumb 200");
        assert!(!layer_ok.body().is_empty());
        // HEAD 応答は本文空で Content-Length が GET と一致
        let layer_head = reply(
            Some(&with),
            &request("HEAD", &layer_path, &[]),
            &origin,
            true,
        );
        assert_eq!(layer_head.status(), StatusCode::OK);
        assert!(layer_head.body().is_empty());
        assert_eq!(
            layer_head.headers().get(header::CONTENT_LENGTH).unwrap(),
            &layer_ok.body().len().to_string()
        );
        assert_eq!(
            get(
                &with,
                format!("/edit/{s}/layer/{}/{}/9/9", thumb.key, thumb.level)
            )
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(&without, layer_path.clone()).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );

        // 閉じたら 404
        editor::close(session.engine().unwrap(), &s);
        assert_eq!(
            get(&with, format!("/edit/{s}/mask/{}/0/0/0", mv.key)).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(get(&with, layer_path).status(), StatusCode::NOT_FOUND);
        session.close();
    }

    #[test]
    fn serves_model_mesh_and_orbit_with_limits_and_origin_gates() {
        let dir = tempfile::tempdir().unwrap();
        let services = kura_core::library::Services::new(Arc::new(kura_core::media::NoBackend))
            .with_engine(Arc::new(Factory));
        let session = kura_core::library::LibrarySession::create(
            &dir.path().join("L"),
            Arc::new(|_| {}),
            services,
        )
        .unwrap();
        let layout = session.library().layout();
        let db = session.library().db();
        let origin = release();
        let with = Served {
            layout,
            engine: session.engine(),
            db: Some(db),
        };

        let cube_hash = "1111111111111111111111111111111111111111111111111111111111111111";
        let big_hash = "2222222222222222222222222222222222222222222222222222222222222222";
        let missing_hash = "3333333333333333333333333333333333333333333333333333333333333333";
        let orphan_hash = "4444444444444444444444444444444444444444444444444444444444444444";

        let cube_bytes = kura_test_support::model_build::sample_glbs()
            .unwrap()
            .into_iter()
            .find(|(n, _)| *n == "cube")
            .unwrap()
            .1;
        let cube_path =
            layout.content_path(&kura_core::library::parse_hex32(cube_hash).unwrap(), "glb");
        std::fs::create_dir_all(cube_path.parent().unwrap()).unwrap();
        std::fs::write(&cube_path, &cube_bytes).unwrap();

        // 非 glb ファイル（DB 上は model 登録して 415 経路を検証）
        let mp4_path = layout.content_path(&kura_core::library::parse_hex32(HASH).unwrap(), "mp4");
        std::fs::create_dir_all(mp4_path.parent().unwrap()).unwrap();
        std::fs::write(&mp4_path, b"0123456789").unwrap();

        // 未登録・孤立 glb ファイル（ディスクにあっても DB 未登録なら 404）
        let orphan_path = layout.content_path(
            &kura_core::library::parse_hex32(orphan_hash).unwrap(),
            "glb",
        );
        std::fs::create_dir_all(orphan_path.parent().unwrap()).unwrap();
        std::fs::write(&orphan_path, &cube_bytes).unwrap();

        // 250,000 超の頂点数を宣言する軽量 glb（413 を確認。メモリ確保しない）
        let over_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
            "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 260_000, "type": "VEC3" }],
            "bufferViews": [{ "buffer": 0, "byteLength": 12 }],
            "buffers": [{ "byteLength": 12 }]
        });
        let over_bytes = kura_test_support::model_build::glb_bytes(&over_json, &[0u8; 12]);
        let big_path =
            layout.content_path(&kura_core::library::parse_hex32(big_hash).unwrap(), "glb");
        std::fs::create_dir_all(big_path.parent().unwrap()).unwrap();
        std::fs::write(&big_path, &over_bytes).unwrap();

        // DB に model アイテムとして登録（orphan_hash は登録しない）
        let insert_sql = format!(
            "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at) VALUES
               (X'{cube_hash}', 'glb', 'model', {}, 'cube', 'cube.glb', 1, 1),
               (X'{big_hash}', 'glb', 'model', {}, 'big', 'big.glb', 1, 1),
               (X'{HASH}', 'mp4', 'model', 10, 'bad', 'bad.mp4', 1, 1);",
            cube_bytes.len(),
            over_bytes.len(),
        );
        db.write(move |conn| {
            conn.execute_batch(&insert_sql)?;
            Ok(())
        })
        .unwrap();

        // 外部 Origin は gate() で 403
        let bad_origin = gate(
            MAIN_WEBVIEW,
            &request(
                "GET",
                &format!("/model/{cube_hash}/mesh"),
                &[("Origin", "https://evil.example")],
            ),
            &origin,
        );
        let Gate::Done(denied) = bad_origin else {
            panic!("foreign origin must be rejected");
        };
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        // /model/{hash}/mesh 200 + X-Kura-Mesh-Version: 1 + HEAD
        let mesh_ok = reply(
            Some(&with),
            &request("GET", &format!("/model/{cube_hash}/mesh"), &[]),
            &origin,
            false,
        );
        assert_eq!(mesh_ok.status(), StatusCode::OK);
        assert_eq!(
            header_of(&mesh_ok, "content-type").as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(
            header_of(&mesh_ok, "x-kura-mesh-version").as_deref(),
            Some("1")
        );
        assert_eq!(
            header_of(&mesh_ok, "cache-control").as_deref(),
            Some("private, max-age=300")
        );
        assert_eq!(&mesh_ok.body()[..4], b"KMSH");
        assert_decorated(&mesh_ok, &origin, "model mesh 200");

        let mesh_head = reply(
            Some(&with),
            &request("HEAD", &format!("/model/{cube_hash}/mesh"), &[]),
            &origin,
            true,
        );
        assert_eq!(mesh_head.status(), StatusCode::OK);
        assert!(mesh_head.body().is_empty());
        assert_eq!(
            header_of(&mesh_head, "content-length"),
            Some(mesh_ok.body().len().to_string())
        );

        // 413（上限超過）・404（未存在・孤立未登録）・415（glb 以外）
        assert_eq!(
            reply(
                Some(&with),
                &request("GET", &format!("/model/{big_hash}/mesh"), &[]),
                &origin,
                false
            )
            .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            reply(
                Some(&with),
                &request("GET", &format!("/model/{missing_hash}/mesh"), &[]),
                &origin,
                false
            )
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            reply(
                Some(&with),
                &request("GET", &format!("/model/{orphan_hash}/mesh"), &[]),
                &origin,
                false
            )
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            reply(
                Some(&with),
                &request("GET", &format!("/model/{orphan_hash}/orbit"), &[]),
                &origin,
                false
            )
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            reply(
                Some(&with),
                &request("GET", &format!("/model/{HASH}/mesh"), &[]),
                &origin,
                false
            )
            .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        // /model/{hash}/orbit 200 PNG + クエリ丸め & クランプ
        let orbit_ok = reply(
            Some(&with),
            &request(
                "GET",
                &format!("/model/{cube_hash}/orbit?yaw=45&pitch=999&w=50"),
                &[],
            ),
            &origin,
            false,
        );
        assert_eq!(orbit_ok.status(), StatusCode::OK);
        assert_eq!(
            header_of(&orbit_ok, "content-type").as_deref(),
            Some("image/png")
        );
        assert_eq!(&orbit_ok.body()[..8], b"\x89PNG\r\n\x1a\n");
        assert_decorated(&orbit_ok, &origin, "model orbit 200");
        session.close();
    }
}
