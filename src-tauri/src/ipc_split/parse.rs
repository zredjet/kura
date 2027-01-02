//! tauri-specta 出力のコメント・文字列・テンプレートリテラル・括弧認識パーサ。

use std::collections::{BTreeMap, BTreeSet};

use super::SplitError;

pub(super) struct CommandEntry {
    pub(super) rust_name: String,
    pub(super) raw: String,
}

pub(super) struct ConstDecl {
    pub(super) name: String,
    pub(super) raw: String,
}

pub(super) struct TypeDecl {
    pub(super) name: String,
    pub(super) raw: String,
    pub(super) rhs: String,
}

/// 文字列リテラル・コメントを飛ばしながら UTF-8 文字境界を保って進める軽量 TS 字句補助。
pub(super) struct TsScan<'a> {
    pub(super) src: &'a str,
    bytes: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> TsScan<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, needle: &str) -> bool {
        self.bytes[self.pos..].starts_with(needle.as_bytes())
    }

    /// UTF-8 文字境界を壊さずに 1 文字進める（マルチバイト文字上で `pos += 1` しない）。
    fn advance_char(&mut self) {
        if let Some(ch) = self.src[self.pos..].chars().next() {
            self.pos += ch.len_utf8();
        } else {
            self.pos = self.bytes.len();
        }
    }

    fn skip_line_comment(&mut self) -> bool {
        if self.starts_with("//") {
            self.pos += 2;
            while let Some(b) = self.peek() {
                if b == b'\n' {
                    self.pos += 1;
                    break;
                }
                self.advance_char();
            }
            return true;
        }
        false
    }

    fn skip_block_comment(&mut self) -> bool {
        if self.starts_with("/*") {
            self.pos += 2;
            while !self.is_eof() {
                if self.starts_with("*/") {
                    self.pos += 2;
                    return true;
                }
                self.advance_char();
            }
            return true;
        }
        false
    }

    fn skip_quoted_string(&mut self, quote: u8) {
        self.pos += 1;
        while let Some(b) = self.peek() {
            if b == b'\\' {
                self.pos += 1;
                if !self.is_eof() {
                    self.advance_char();
                }
            } else if b == quote {
                self.pos += 1;
                break;
            } else {
                self.advance_char();
            }
        }
    }

    /// バッククォート文字列を `${ ... }` 補間（ネストした波括弧・文字列・コメント含む）ごと飛ばす。
    fn skip_template_literal(&mut self) {
        self.pos += 1; // '`'
        while let Some(b) = self.peek() {
            if b == b'\\' {
                self.pos += 1;
                if !self.is_eof() {
                    self.advance_char();
                }
            } else if b == b'`' {
                self.pos += 1;
                break;
            } else if b == b'$' && self.bytes.get(self.pos + 1) == Some(&b'{') {
                self.pos += 1; // '$'
                let _ = self.skip_balanced(b'{', b'}');
            } else {
                self.advance_char();
            }
        }
    }

    fn skip_string(&mut self) -> bool {
        let Some(quote) = self.peek() else {
            return false;
        };
        match quote {
            b'"' | b'\'' => {
                self.skip_quoted_string(quote);
                true
            }
            b'`' => {
                self.skip_template_literal();
                true
            }
            _ => false,
        }
    }

    fn skip_trivia(&mut self) -> bool {
        self.skip_line_comment() || self.skip_block_comment() || self.skip_string()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// 現在の開き括弧（`{` / `(` / `[` / `<`）に対応する閉じ括弧の直後まで進める。
    /// `<...>` のときはアロー型 `=>` の `>` を閉じ括弧として誤消費しない。
    pub(super) fn skip_balanced(&mut self, open: u8, close: u8) -> Result<(), SplitError> {
        if self.peek() != Some(open) {
            return Err(SplitError::Parse(format!(
                "位置 {} で '{}' を期待しました",
                self.pos, open as char
            )));
        }
        self.pos += 1;
        let mut depth = 1usize;
        while !self.is_eof() && depth > 0 {
            if self.skip_trivia() {
                continue;
            }
            let b = self.bytes[self.pos];
            if open == b'<' && b == b'=' && self.bytes.get(self.pos + 1) == Some(&b'>') {
                self.pos += 2;
                continue;
            }
            if b == open {
                depth += 1;
                self.pos += 1;
            } else if b == close {
                depth -= 1;
                self.pos += 1;
            } else {
                self.advance_char();
            }
        }
        if depth != 0 {
            return Err(SplitError::Parse(format!(
                "'{}' に対応する閉じ括弧がありません",
                open as char
            )));
        }
        Ok(())
    }

    /// 括弧深さ 0 の `;` の直後まで進める。
    fn skip_to_top_semicolon(&mut self) -> Result<(), SplitError> {
        let mut brace = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        while !self.is_eof() {
            if self.skip_trivia() {
                continue;
            }
            let b = self.bytes[self.pos];
            match b {
                b'{' => {
                    brace += 1;
                    self.pos += 1;
                }
                b'}' => {
                    brace = brace.saturating_sub(1);
                    self.pos += 1;
                }
                b'(' => {
                    paren += 1;
                    self.pos += 1;
                }
                b')' => {
                    paren = paren.saturating_sub(1);
                    self.pos += 1;
                }
                b'[' => {
                    bracket += 1;
                    self.pos += 1;
                }
                b']' => {
                    bracket = bracket.saturating_sub(1);
                    self.pos += 1;
                }
                b';' if brace == 0 && paren == 0 && bracket == 0 => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => self.advance_char(),
            }
        }
        Err(SplitError::Parse(
            "宣言終端のセミコロン `;` が見つかりません".into(),
        ))
    }

    fn read_ident(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                self.pos += 1;
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }
}

/// オブジェクト本体（`{ ... }` の中身）をトップレベルのカンマ区切りエントリ列へ分割する。
/// `typedError<T, E>` の型引数カンマを誤分割しないよう `=>` を除外して `<` / `>` の深さも追跡する。
pub(super) fn split_object_entries(body: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut sc = TsScan::new(body);
    let mut entry_start = 0usize;
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut angle = 0usize;

    while !sc.is_eof() {
        if sc.skip_trivia() {
            continue;
        }
        let b = sc.bytes[sc.pos];
        if b == b'=' && sc.bytes.get(sc.pos + 1) == Some(&b'>') {
            sc.pos += 2;
            continue;
        }
        match b {
            b'{' => {
                brace += 1;
                sc.pos += 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                sc.pos += 1;
            }
            b'(' => {
                paren += 1;
                sc.pos += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                sc.pos += 1;
            }
            b'[' => {
                bracket += 1;
                sc.pos += 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                sc.pos += 1;
            }
            b'<' => {
                angle += 1;
                sc.pos += 1;
            }
            b'>' => {
                angle = angle.saturating_sub(1);
                sc.pos += 1;
            }
            b',' if brace == 0 && paren == 0 && bracket == 0 && angle == 0 => {
                let slice = body[entry_start..sc.pos].trim();
                if !slice.is_empty() {
                    entries.push(slice.to_string());
                }
                sc.pos += 1;
                entry_start = sc.pos;
            }
            _ => sc.advance_char(),
        }
    }
    let tail = body[entry_start..].trim();
    if !tail.is_empty() {
        entries.push(tail.to_string());
    }
    entries
}

fn preview_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// コマンドエントリからコメント・文字列外の `__TAURI_INVOKE("...")` / `__TAURI_INVOKE<T>("...")` の
/// コマンド名を抽出する。
pub(super) fn extract_invoke_command_name(entry: &str) -> Result<String, SplitError> {
    let mut sc = TsScan::new(entry);
    while !sc.is_eof() {
        if sc.skip_trivia() {
            continue;
        }
        let b = sc.bytes[sc.pos];
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let ident = sc.read_ident();
            if ident != "__TAURI_INVOKE" {
                continue;
            }
            sc.skip_ws();
            if sc.peek() == Some(b'<') {
                sc.skip_balanced(b'<', b'>')?;
                sc.skip_ws();
            }
            if sc.peek() != Some(b'(') {
                return Err(SplitError::Parse(format!(
                    "__TAURI_INVOKE の後に '(' がありません: {}",
                    preview_chars(entry, 80)
                )));
            }
            sc.pos += 1;
            sc.skip_ws();
            let quote = match sc.peek() {
                Some(b'"') => b'"',
                Some(b'\'') => b'\'',
                _ => {
                    return Err(SplitError::Parse(format!(
                        "__TAURI_INVOKE の第 1 引数が文字列リテラルではありません: {}",
                        preview_chars(entry, 80)
                    )));
                }
            };
            sc.pos += 1;
            let mut out = String::new();
            while let Some(ch_b) = sc.peek() {
                if ch_b == b'\\' {
                    sc.pos += 1;
                    if let Some(esc) = sc.src[sc.pos..].chars().next() {
                        out.push(esc);
                        sc.pos += esc.len_utf8();
                    }
                } else if ch_b == quote {
                    return Ok(out);
                } else if let Some(ch) = sc.src[sc.pos..].chars().next() {
                    out.push(ch);
                    sc.pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            return Err(SplitError::Parse(
                "__TAURI_INVOKE コマンド名の引用符が閉じていません".into(),
            ));
        }
        sc.advance_char();
    }
    Err(SplitError::Parse(format!(
        "コマンド定義に __TAURI_INVOKE が見つかりません: {}",
        preview_chars(entry, 80)
    )))
}

/// コード片が識別子参照として `needle` を含むかコメント・文字列除外で判定する（`typedError` 判定等）。
pub(super) fn contains_code_ident(code: &str, needle: &str) -> bool {
    let mut sc = TsScan::new(code);
    while !sc.is_eof() {
        if sc.skip_trivia() {
            continue;
        }
        let b = sc.bytes[sc.pos];
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            if sc.read_ident() == needle {
                return true;
            }
            continue;
        }
        sc.advance_char();
    }
    false
}

/// TS コード片（コマンド署名・イベント署名・型 RHS）から型識別子参照を抽出する。
/// - コメント・通常文字列（`'` / `"`）は除外
/// - テンプレートリテラル型（`` `prefix-${TypeA}` ``）内の `${...}` 補間は再帰走査して抽出
/// - オブジェクトプロパティキー・関数仮引数名・名前付きタプルラベル（直前が `{` / `(` / `[` / `,` / `;` / `readonly` で直後が `:` / `?:`）は除外し、
///   条件型 `T extends X ? TypeA : TypeB` の `TypeA`（直前が `?`）は正しく型参照として保持する
pub(super) fn extract_referenced_types(
    code: &str,
    all_types: &BTreeMap<String, TypeDecl>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_referenced_types_into(code, all_types, &mut out);
    out
}

fn collect_referenced_types_into(
    code: &str,
    all_types: &BTreeMap<String, TypeDecl>,
    out: &mut BTreeSet<String>,
) {
    let mut sc = TsScan::new(code);
    let mut prev_sig: Option<u8> = None;
    let mut prev_was_readonly = false;

    while !sc.is_eof() {
        if sc.skip_line_comment() || sc.skip_block_comment() {
            continue;
        }
        if let Some(b) = sc.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                sc.skip_ws();
                continue;
            }
            if b == b'"' || b == b'\'' {
                sc.skip_quoted_string(b);
                prev_sig = Some(b);
                prev_was_readonly = false;
                continue;
            }
            if b == b'`' {
                // テンプレートリテラル内の `${...}` 補間型を再帰抽出
                sc.pos += 1;
                while let Some(tb) = sc.peek() {
                    if tb == b'\\' {
                        sc.pos += 1;
                        if !sc.is_eof() {
                            sc.advance_char();
                        }
                    } else if tb == b'`' {
                        sc.pos += 1;
                        break;
                    } else if tb == b'$' && sc.bytes.get(sc.pos + 1) == Some(&b'{') {
                        sc.pos += 1; // '$'
                        let expr_brace = sc.pos;
                        if sc.skip_balanced(b'{', b'}').is_ok() {
                            let inner = &sc.src[expr_brace + 1..sc.pos - 1];
                            collect_referenced_types_into(inner, all_types, out);
                        }
                    } else {
                        sc.advance_char();
                    }
                }
                prev_sig = Some(b'`');
                prev_was_readonly = false;
                continue;
            }
            if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
                let ident = sc.read_ident();
                if all_types.contains_key(ident) {
                    let saved = sc.pos;
                    sc.skip_ws();
                    let followed_by_colon = match sc.peek() {
                        Some(b':') => true,
                        Some(b'?') => {
                            sc.pos += 1;
                            sc.skip_ws();
                            sc.peek() == Some(b':')
                        }
                        _ => false,
                    };
                    sc.pos = saved;

                    let key_position = prev_was_readonly
                        || matches!(
                            prev_sig,
                            None | Some(b'{') | Some(b'(') | Some(b'[') | Some(b',') | Some(b';')
                        );
                    if !(followed_by_colon && key_position) {
                        out.insert(ident.to_string());
                    }
                }
                prev_was_readonly = ident == "readonly";
                prev_sig = Some(b'A');
                continue;
            }
            prev_sig = Some(b);
            prev_was_readonly = false;
            sc.advance_char();
        }
    }
}

pub(super) struct ParsedSpecta {
    pub(super) commands: Vec<CommandEntry>,
    pub(super) events_body: String,
    pub(super) constants: Vec<ConstDecl>,
    pub(super) types: BTreeMap<String, TypeDecl>,
}

/// `tauri-specta` の単一 TS 出力をコマンド・イベント・定数・型定義へ構造解析する。
pub(super) fn parse_specta_ts(rendered: &str) -> Result<ParsedSpecta, SplitError> {
    let runtime_marker = "/* Tauri Specta runtime */";
    let Some(runtime_pos) = rendered.find(runtime_marker) else {
        return Err(SplitError::Parse(
            "`/* Tauri Specta runtime */` セクションが見つかりません".into(),
        ));
    };
    let main_src = &rendered[..runtime_pos];

    let mut sc = TsScan::new(main_src);
    let mut commands = Vec::new();
    let mut events_body = None;
    let mut constants = Vec::new();
    let mut types = BTreeMap::new();
    let mut pending_doc_start: Option<usize> = None;

    while !sc.is_eof() {
        sc.skip_ws();
        if sc.is_eof() {
            break;
        }
        if sc.starts_with("/**") {
            if pending_doc_start.is_none() {
                pending_doc_start = Some(sc.pos);
            }
            sc.skip_block_comment();
            continue;
        }
        if sc.skip_line_comment() || sc.skip_block_comment() {
            pending_doc_start = None;
            continue;
        }
        if sc.starts_with("import ") || sc.starts_with("import{") || sc.starts_with("import*") {
            pending_doc_start = None;
            sc.skip_to_top_semicolon()?;
            continue;
        }

        let decl_start = pending_doc_start.take().unwrap_or(sc.pos);
        if sc.starts_with("export const ") {
            sc.pos += "export const ".len();
            sc.skip_ws();
            let name = sc.read_ident().to_string();
            sc.skip_ws();
            if sc.peek() != Some(b'=') {
                return Err(SplitError::Parse(format!(
                    "`export const {name}` に `=` がありません"
                )));
            }
            sc.pos += 1;
            sc.skip_ws();

            if name == "commands" {
                let brace_start = sc.pos;
                sc.skip_balanced(b'{', b'}')?;
                let inner = &main_src[brace_start + 1..sc.pos - 1];
                sc.skip_ws();
                if sc.peek() == Some(b';') {
                    sc.pos += 1;
                }
                for raw in split_object_entries(inner) {
                    let rust_name = extract_invoke_command_name(&raw)?;
                    commands.push(CommandEntry { rust_name, raw });
                }
            } else if name == "events" {
                let brace_start = sc.pos;
                sc.skip_balanced(b'{', b'}')?;
                let inner = &main_src[brace_start + 1..sc.pos - 1];
                sc.skip_ws();
                if sc.peek() == Some(b';') {
                    sc.pos += 1;
                }
                events_body = Some(inner.trim().to_string());
            } else {
                sc.skip_to_top_semicolon()?;
                let raw = main_src[decl_start..sc.pos].trim().to_string();
                constants.push(ConstDecl { name, raw });
            }
            continue;
        }

        if sc.starts_with("export type ") {
            sc.pos += "export type ".len();
            sc.skip_ws();
            let name = sc.read_ident().to_string();
            sc.skip_ws();
            if sc.peek() == Some(b'<') {
                sc.skip_balanced(b'<', b'>')?;
                sc.skip_ws();
            }
            if sc.peek() != Some(b'=') {
                return Err(SplitError::Parse(format!(
                    "`export type {name}` に `=` がありません"
                )));
            }
            sc.pos += 1;
            let rhs_start = sc.pos;
            sc.skip_to_top_semicolon()?;
            let rhs = main_src[rhs_start..sc.pos - 1].trim().to_string();
            let raw = main_src[decl_start..sc.pos].trim().to_string();
            if types.contains_key(&name) {
                return Err(SplitError::DuplicateType(name));
            }
            types.insert(name.clone(), TypeDecl { name, raw, rhs });
            continue;
        }

        return Err(SplitError::Parse(format!(
            "位置 {} に予期しないトップレベル構文があります: {}",
            sc.pos,
            preview_chars(&main_src[sc.pos..], 60)
        )));
    }

    let events_body = events_body
        .ok_or_else(|| SplitError::Parse("`export const events` が見つかりません".into()))?;
    if commands.is_empty() {
        return Err(SplitError::Parse(
            "`export const commands` にコマンドが 1 件もありません".into(),
        ));
    }

    Ok(ParsedSpecta {
        commands,
        events_body,
        constants,
        types,
    })
}
