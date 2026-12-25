use std::fmt::Write as _;
use std::path::Path;

use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};

/// Video container extensions this app may produce (also used to spot the work-dir product).
pub const OUTPUT_EXTS: &[&str] = &["mp4", "mkv", "webm", "flv", "mov"];

/// Audio containers produced by `-x --audio-format`.
pub const AUDIO_OUTPUT_EXTS: &[&str] = &["m4a", "mp3", "flac", "opus", "ogg", "aac", "wav"];

const M4A_EXTS: &[&str] = &["m4a"];
const MP3_EXTS: &[&str] = &["mp3"];
const FLAC_EXTS: &[&str] = &["flac"];

/// Extensions that count as "the same file" for skip-existing checks. Audio
/// containers are distinct: an existing .m4a must not block a new .mp3 of the
/// same source, and save-as-copy numbering only counts same-container files.
pub fn conflict_exts(audio_format: Option<&str>) -> &'static [&'static str] {
    match audio_format {
        Some("m4a") => M4A_EXTS,
        Some("mp3") => MP3_EXTS,
        Some("flac") => FLAC_EXTS,
        Some(_) => AUDIO_OUTPUT_EXTS,
        None => OUTPUT_EXTS,
    }
}

pub fn path_is_audio_output(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    AUDIO_OUTPUT_EXTS
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext))
}

/// The app's own escape guard: a whole `.`, `..`, or empty segment is a
/// template-escape attempt that yt-dlp cannot produce (validate rejects the
/// literals, and substituted values cannot contain '/'), so it is folded to
/// `_` before any other layer sees it. This deliberately diverges from
/// yt-dlp, which resolves a `..` segment as a parent reference on Windows
/// and leaves it on Unix — the app refuses to ever write one.
fn guard_dot_segment(seg: &str) -> String {
    if seg.is_empty() || seg == "." || seg == ".." {
        "_".into()
    } else {
        seg.to_string()
    }
}

/// Reject templates that could escape the chosen save directory.
pub fn validate_output_template(template: &str) -> Result<(), String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err("文件名模板不能为空".into());
    }
    validate_path_shape(trimmed)?;
    reject_trailing_separator(trimmed)?;
    validate_template_fields(trimmed)?;
    // The `>` formats are baked to literals before the template reaches
    // yt-dlp, so everything above only sees what was typed by hand. Bake with
    // any date and check the result too: `%(timestamp>/tmp/evil)s_…` becomes
    // an absolute path, and `output_dir.join` discards the work directory
    // entirely for an absolute argument; `%(timestamp>%Y/)s` bakes into a
    // trailing separator. The date itself does not matter — the shape is what
    // is being checked.
    let baked = bake_local_datetime_tokens(trimmed, &Local::now());
    if baked != trimmed {
        validate_path_shape(&baked)?;
        reject_trailing_separator(&baked)?;
    }
    Ok(())
}

/// A trailing separator names a directory, not a file: yt-dlp cannot deliver
/// it, and the preview's empty last segment would diverge from the copy
/// numbering that appends to the template's end.
fn reject_trailing_separator(path: &str) -> Result<(), String> {
    if path.ends_with(['/', '\\']) {
        return Err("文件名模板不能以路径分隔符结尾".into());
    }
    Ok(())
}

/// Reject a template whose shape would put the output outside its directory.
fn validate_path_shape(path: &str) -> Result<(), String> {
    if looks_like_absolute_path(path) {
        return Err("文件名模板不能使用绝对路径".into());
    }
    for seg in path.split(['/', '\\']) {
        if seg == ".." || seg == "." {
            return Err("文件名模板不能包含相对路径段（. 或 ..）".into());
        }
    }
    Ok(())
}

/// Fields the app substitutes itself, and therefore the only ones a template
/// may use: yt-dlp expands every field it knows, and its template syntax
/// reaches the filesystem path.
const ALLOWED_TEMPLATE_FIELDS: &[&str] = &[
    "title",
    "id",
    "uploader",
    "ext",
    "playlist_index",
    "upload_date",
    "timestamp",
    "release_timestamp",
    "epoch",
];

/// Reject a template field the app does not substitute.
///
/// The separator split above cannot see this one: to it `%(playlist_index|..)s`
/// is a single segment, but yt-dlp resolves it to `..` for a single-part video,
/// so the file lands above the work directory (verified against the pinned
/// 2026.08.19 build). A `>` format is checked as well — it is baked to a
/// literal before yt-dlp runs, so `%(timestamp>..)s` turns into a real `..`.
///
/// A `>` format is accepted only on a field the bake expands (verified
/// against the pinned 2026.12.12 build). yt-dlp ends every token at the first
/// `)`, so `%(timestamp|0>%Y (%H))s` is a KeyError there, and it reads the
/// text after a `|default` as part of the default: `%(timestamp|0>%Y)s`
/// expands to the raw epoch and `%(title>%Y)s` to `NA`. The default is
/// dropped, because the bake always has a value to render.
fn validate_template_fields(template: &str) -> Result<(), String> {
    let mut rest = template;
    while let Some(start) = next_token_start(rest) {
        let after = &rest[start + 2..];
        let close =
            token_close(after).ok_or_else(|| "文件名模板里有未闭合的 %(...) 字段".to_string())?;
        let inner = &after[..close];
        let (field, format) = match inner.split_once('>') {
            Some((field, format)) => (field, Some(format)),
            None => (inner, None),
        };
        // `%(field|default)s` substitutes the default when the field is empty.
        // The substituted *value* cannot escape: yt-dlp rewrites separators in
        // anything it substitutes (a title of `../../escape` lands as one
        // directory entry). The default is template text, though, so it is the
        // part that has to be checked — `%(playlist_index|..)s` was the escape.
        let (field, default) = match field.split_once('|') {
            Some((field, default)) => (field, Some(default)),
            None => (field, None),
        };
        if !ALLOWED_TEMPLATE_FIELDS.contains(&field) {
            return Err(format!("文件名模板不支持字段 %({inner})s"));
        }
        if let Some(default) = default
            && (default.contains(['/', '\\', ':'])
                || default == "."
                || default == ".."
                || default.is_empty())
        {
            return Err(format!("文件名模板的默认值不能是路径：%({inner})s"));
        }
        if let Some(format) = format {
            if format.contains("..") {
                return Err(format!("文件名模板的日期格式不能包含 ..：%({inner})s"));
            }
            if !is_baked_datetime_field(field) {
                return Err(format!("文件名模板不支持字段 %({inner})s"));
            }
            // Chrono renders the format, and `to_string()` on a render it
            // fails panics; yt-dlp refuses the token unbaked.
            if !datetime_format_renders(format) {
                return Err(format!("文件名模板的日期格式无效：%({inner})s"));
            }
        }
        rest = &after[close + 1..];
    }
    Ok(())
}

/// Offset of the next `%(` that opens a token in `text`, or `None`. A `%%`
/// pair is a literal percent for yt-dlp (its token regex starts at a `%` not
/// preceded by one, and the pair collapses to one `%`), so `%%(title)s` is
/// text, not a field: `%%%(title)s` is a token, `%%(title)s` is not.
fn next_token_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            i += 1;
        } else if bytes.get(i + 1) == Some(&b'%') {
            i += 2;
        } else if bytes.get(i + 1) == Some(&b'(') {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// Offset of the `)` closing the token that starts at `after` (the text
/// following `%(`), or `None` when the token is unclosed. yt-dlp ends every
/// token at the first `)` and cannot expand a `>` token containing one, so
/// the app's own `>` token (a `>` before the first `)`) ends at the first `)`
/// followed by the `s` conversion the bake requires, which lets its chrono
/// format contain parentheses. Every other token ends at the first `)`.
/// Validation and the bake share this boundary, so the format checked is the
/// format rendered.
fn token_close(after: &str) -> Option<usize> {
    let first = after.find(')')?;
    if after[..first].contains('>') {
        after.find(")s")
    } else {
        Some(first)
    }
}

/// Fields whose `>` format the app bakes with chrono before yt-dlp runs.
const BAKED_DATETIME_FIELDS: &[&str] = &["timestamp", "release_timestamp", "epoch", "upload_date"];

fn is_baked_datetime_field(field: &str) -> bool {
    BAKED_DATETIME_FIELDS.contains(&field)
}

/// True when `StrftimeItems` understands every spec in `fmt`: it yields
/// `Item::Error` for each one it does not, and formatting stops with an error
/// on the first of them.
fn chrono_parses(fmt: &str) -> bool {
    !StrftimeItems::new(fmt).any(|item| matches!(item, Item::Error))
}

/// True when the bake renders `fmt` on a local timestamp, the only `>` format
/// a template may carry. Parsing is not enough: a spec chrono accepts for
/// parsing only (`%#z` yields an item with no formatting arm) fails when a
/// `DateTime<Local>` is formatted, and yt-dlp refuses an unbaked `>` token,
/// so the check is the rendering itself.
fn datetime_format_renders(fmt: &str) -> bool {
    chrono_parses(fmt) && format_datetime(&Local::now(), fmt).is_some()
}

/// `when` rendered with a chrono `>` format, or `None` when chrono rejects
/// the spec. Validation refuses such a spec up front; a template that reaches
/// the bake anyway keeps its token instead of panicking. yt-dlp does not
/// expand that token: it ends every token at the first `)` and takes the `>`
/// text for a field name, so it refuses the whole template (KeyError).
fn format_datetime(when: &DateTime<Local>, fmt: &str) -> Option<String> {
    let mut out = String::new();
    write!(out, "{}", when.format(fmt)).ok()?;
    Some(out)
}

/// True for OS-absolute paths and for Unix-style roots that Windows does not
/// treat as absolute (e.g. `/virtual/...`).
fn looks_like_absolute_path(template: &str) -> bool {
    if Path::new(template).is_absolute() {
        return true;
    }
    if template.starts_with('/') || template.starts_with('\\') {
        return true;
    }
    let bytes = template.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Replace datetime tokens with a concrete local-time string so yt-dlp does not
/// expand `timestamp` in UTC. A `%%` pair is left for yt-dlp to collapse, and
/// a literal `%` in a rendered format is doubled: yt-dlp reads a lone `%` as
/// the start of a token or an escape, so `%(timestamp>%%)s` has to reach it
/// as `%%` to name a file with one percent.
pub fn bake_local_datetime_tokens(template: &str, when: &DateTime<Local>) -> String {
    expand_datetime_tokens(template, when)
}

fn expand_datetime_tokens(template: &str, when: &DateTime<Local>) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    // Non-token text is copied as verbatim spans (`template[copied..i]`), never
    // re-encoded byte by byte: `u8 as char` mapped each UTF-8 byte to a Latin-1
    // codepoint (视 → è§†), so a second bake stacked another layer and
    // pause/resume renamed the file. `%` cannot appear inside a multi-byte
    // UTF-8 sequence, so scanning bytes for it never lands mid-character, and
    // every slice below starts and ends on a char boundary.
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && bytes.get(i + 1) == Some(&b'%') {
            // A literal percent pair: no token starts inside it, and the
            // pair as a whole is yt-dlp's text.
            i += 2;
            continue;
        }
        if bytes[i] == b'%'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'('
            && let Some(rel_close) = token_close(&template[i + 2..])
        {
            // The same token boundary `validate_template_fields` reads, so
            // the `>` format baked here is exactly the one validation checked
            // with chrono. Only the `s` conversion is baked.
            let inner = &template[i + 2..i + 2 + rel_close];
            let close_end = i + 2 + rel_close + 1;
            if bytes.get(close_end) == Some(&b's') {
                let token_end = close_end + 1;
                if let Some((field, fmt)) = inner.split_once('>') {
                    // `%(field|default>fmt)s`: the bake always has a value,
                    // so the default never applies and is dropped, as the
                    // preview drops it.
                    let field = field.split('|').next().unwrap_or(field);
                    if is_baked_datetime_field(field)
                        && let Some(formatted) = format_datetime(when, fmt)
                    {
                        out.push_str(&template[copied..i]);
                        out.push_str(&escape_template_percent(&formatted));
                        i = token_end;
                        copied = i;
                        continue;
                    }
                } else if inner == "upload_date" || inner == "timestamp" {
                    out.push_str(&template[copied..i]);
                    out.push_str(&when.format("%Y-%m-%dT%H-%M-%S").to_string());
                    i = token_end;
                    copied = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&template[copied..]);
    out
}

/// `literal` with every `%` doubled, so yt-dlp's template read leaves one
/// `%` per pair and starts no token inside the literal.
fn escape_template_percent(literal: &str) -> String {
    literal.replace('%', "%%")
}

/// Replace every `%(playlist_index)…` token with `page_index` rendered by
/// the token's own spec — the value [`preview_filename`] predicts with. A
/// download run is one video (`--no-playlist`), where yt-dlp has no
/// playlist and writes `NA` for the field. A token
/// [`substitute_fields`] cannot reproduce stays verbatim for yt-dlp.
pub fn bake_page_index(template: &str, page_index: u32) -> String {
    substitute_fields(
        template,
        |field| (field == "playlist_index").then_some(FieldValue::Number(page_index)),
        false,
    )
}

/// True when `template` contains the per-video identity token `%(id)s`. A
/// `%%(id)s` pair is literal text for yt-dlp — the filename it names carries
/// no id — so only a token the scan opens counts.
///
/// Only an identity-bearing template predicts one filename for one video; a
/// title-only template maps distinct videos sharing a title to the same
/// predicted path, so callers must not treat a file at that path as proof
/// that the video exists.
pub fn template_has_video_identity(template: &str) -> bool {
    let mut rest = template;
    while let Some(start) = next_token_start(rest) {
        if rest[start + 2..].starts_with("id)s") {
            return true;
        }
        rest = &rest[start + 1..];
    }
    false
}

pub fn preview_filename(
    template: &str,
    title: &str,
    id: &str,
    uploader: &str,
    ext: &str,
    playlist_index: u32,
) -> String {
    preview_filename_at(
        template,
        title,
        id,
        uploader,
        ext,
        playlist_index,
        &Local::now(),
    )
}

pub fn preview_filename_at(
    template: &str,
    title: &str,
    id: &str,
    uploader: &str,
    ext: &str,
    playlist_index: u32,
    when: &DateTime<Local>,
) -> String {
    let mut out = expand_datetime_tokens(template, when);
    // Substituted values get yt-dlp's own field sanitizing before the token's
    // format spec applies, as in `prepare_outtmpl(sanitize=True)`.
    let (title, id, uploader, ext) = (
        yt_dlp_value_sanitize(title),
        yt_dlp_value_sanitize(id),
        yt_dlp_value_sanitize(uploader),
        yt_dlp_value_sanitize(ext),
    );
    out = substitute_fields(
        &out,
        |field| match field {
            "title" => Some(FieldValue::Text(title.clone())),
            "id" => Some(FieldValue::Text(id.clone())),
            "uploader" => Some(FieldValue::Text(uploader.clone())),
            "ext" => Some(FieldValue::Text(ext.clone())),
            "playlist_index" => Some(FieldValue::Number(playlist_index)),
            _ => None,
        },
        true,
    );
    // Keep '/' as the directory separator from the template. Per segment:
    // the app's escape guard first (a dot segment must never survive, on any
    // platform, whatever the later layers would do with it), then yt-dlp's
    // Windows path layer.
    out.split('/')
        .map(|seg| {
            if seg.contains('%') {
                // Unexpanded template text (a preview of a template validate
                // would reject): leave it visible instead of mangling it.
                seg.to_string()
            } else {
                yt_dlp_path_layer(&guard_dot_segment(seg))
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A field value the preview substitutes, before the token's format spec
/// applies: only a number takes a numeric spec.
enum FieldValue {
    Text(String),
    Number(u32),
}

/// Replace every `%(field|default)SPEC` token that `value_of` resolves with
/// the text yt-dlp (pinned 2026.12.12) writes for it. The default only
/// applies to a missing value, which never happens for these fields, so it is
/// dropped. A `>` inside the token belongs to the datetime bake or to
/// yt-dlp, and a spec [`format_field`] cannot reproduce must stay visible
/// rather than predict a wrong name, so both keep the token verbatim. A `%%`
/// pair is yt-dlp's literal percent, so no token starts inside it
/// (`%%(title)s` is text). With `collapse_literals` the template text copied
/// verbatim becomes the name yt-dlp writes, one `%` per pair; substituted
/// field values are never collapsed, since yt-dlp inserts them as they are.
fn substitute_fields(
    template: &str,
    value_of: impl Fn(&str) -> Option<FieldValue>,
    collapse_literals: bool,
) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    // Verbatim span copy, as in `expand_datetime_tokens`.
    let mut copied = 0;
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1] == b'%' {
            i += 2;
            continue;
        }
        if bytes[i] == b'%'
            && bytes[i + 1] == b'('
            && let Some(rel_close) = template[i + 2..].find(')')
        {
            let inner = &template[i + 2..i + 2 + rel_close];
            let spec = &template[i + 2 + rel_close + 1..];
            let expanded = if inner.contains('>') {
                None
            } else {
                let (field, default) = inner.split_once('|').unwrap_or((inner, "NA"));
                value_of(field).and_then(|value| format_field(spec, &value, default))
            };
            if let Some((text, spec_len)) = expanded {
                push_literal(&mut out, &template[copied..i], collapse_literals);
                out.push_str(&text);
                i = i + 2 + rel_close + 1 + spec_len;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    push_literal(&mut out, &template[copied..], collapse_literals);
    out
}

/// Copy a verbatim template span into `out`, collapsing its `%%` pairs when
/// the result is the final filename rather than a template for yt-dlp.
fn push_literal(out: &mut String, text: &str, collapse: bool) {
    if collapse {
        out.push_str(&collapse_escaped_percent(text));
    } else {
        out.push_str(text);
    }
}

/// `text` with each `%%` pair replaced by one `%`, paired left to right: the
/// way yt-dlp's template read and `%` formatting leave a literal percent pair
/// in the final name (`%%%%` → `%%`, `%%%(title)s` → `%` plus the title).
fn collapse_escaped_percent(text: &str) -> String {
    if !text.contains("%%") {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1] == b'%' {
            // Through the first `%` of the pair; the second is the one dropped.
            out.push_str(&text[copied..=i]);
            i += 2;
            copied = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Largest width or precision the preview reproduces, far above any filename
/// limit (NAME_MAX is 255 bytes on common filesystems). yt-dlp takes the
/// digits verbatim and dies with a MemoryError on a huge one; reproducing it
/// here would allocate that many characters in the sync preview command and
/// abort the process, so such a token stays verbatim.
const MAX_FIELD_SPEC_SIZE: usize = 4096;

/// Render one `%(field|default)SPEC` value the way yt-dlp (pinned 2026.12.12)
/// does. Its regex takes conversion flags, an optional width, an optional
/// `.precision`, an optional length modifier and one required type character
/// after `)`, and hands flags, width, precision and type to Python's `%`
/// formatting unchanged. Flags `-`, `0`, `+`, space and `#` with types `s`
/// and `d` are reproduced here; a `d` on text falls back to the default
/// (yt-dlp's `NA` when none) with the spec dropped. Any other type, a length
/// modifier, or a width or precision above [`MAX_FIELD_SPEC_SIZE`] returns
/// `None` so the token stays verbatim. The second element is the spec's byte
/// length.
fn format_field(spec: &str, value: &FieldValue, default: &str) -> Option<(String, usize)> {
    let bytes = spec.as_bytes();
    let mut i = 0;
    let (mut left_align, mut zero_pad, mut sign) = (false, false, None);
    while i < bytes.len() && matches!(bytes[i], b'-' | b'0' | b'+' | b' ' | b'#') {
        match bytes[i] {
            b'-' => left_align = true,
            b'0' => zero_pad = true,
            // Given both, Python keeps `+`.
            b'+' => sign = Some('+'),
            b' ' => sign = sign.or(Some(' ')),
            _ => {}
        }
        i += 1;
    }
    let width = take_digits(spec, &mut i)?;
    let precision = if bytes.get(i) == Some(&b'.') {
        i += 1;
        Some(take_digits(spec, &mut i)?)
    } else {
        None
    };
    if width > MAX_FIELD_SPEC_SIZE || precision.is_some_and(|p| p > MAX_FIELD_SPEC_SIZE) {
        return None;
    }
    // Length modifiers and the remaining types are not reproduced.
    let text = match bytes.get(i) {
        Some(b's') => {
            i += 1;
            let mut text = match value {
                FieldValue::Text(text) => text.clone(),
                FieldValue::Number(n) => n.to_string(),
            };
            if let Some(p) = precision {
                text = text.chars().take(p).collect();
            }
            pad_spaces(text, width, left_align)
        }
        Some(b'd') => {
            i += 1;
            let FieldValue::Number(n) = value else {
                return Some((default.to_string(), i));
            };
            // Python `%d`: the precision is a minimum digit count, and `0`
            // pads after the sign unless `-` aligns left.
            let mut digits = n.to_string();
            if let Some(p) = precision
                && p > digits.len()
            {
                digits = format!("{}{digits}", "0".repeat(p - digits.len()));
            }
            let sign = sign.map(String::from).unwrap_or_default();
            if zero_pad && !left_align {
                let zeros = "0".repeat(width.saturating_sub(sign.len() + digits.len()));
                format!("{sign}{zeros}{digits}")
            } else {
                pad_spaces(format!("{sign}{digits}"), width, left_align)
            }
        }
        _ => return None,
    };
    Some((text, i))
}

/// The ASCII digit run at `i` as a width or precision, `0` when there is
/// none; `None` when it does not fit a `usize`.
fn take_digits(spec: &str, i: &mut usize) -> Option<usize> {
    let start = *i;
    while *i < spec.len() && spec.as_bytes()[*i].is_ascii_digit() {
        *i += 1;
    }
    if start == *i {
        Some(0)
    } else {
        spec[start..*i].parse().ok()
    }
}

/// Python `%` space padding: `width` counts characters, right-aligned unless
/// `left_align`.
fn pad_spaces(body: String, width: usize, left_align: bool) -> String {
    let padding = " ".repeat(width.saturating_sub(body.chars().count()));
    if left_align {
        format!("{body}{padding}")
    } else {
        format!("{padding}{body}")
    }
}

/// The field-value sanitizer yt-dlp actually applies by default (pinned
/// 2026.11.23, `YoutubeDL.prepare_filename`). Deliberately
/// platform-dependent, because yt-dlp itself is:
/// - non-Windows builds take the plain path — field values only get
///   `/` → U+29F8 and NULs stripped; `?`, `"`, `:` etc. survive verbatim
///   (they are legal on Unix filesystems), and `sanitize_path` is a no-op.
/// - Windows builds run `sanitize_filename(value, restricted=False,
///   is_id=NO_DEFAULT)` — the new rules that map `" * : < > ? | / \` to
///   their full-width counterparts, turn `\n` into a space (via the NUL
///   marker dance) and drop other control chars — and then fix each path
///   segment up like `sanitize_path` does (trailing dot/space → `#`,
///   ASCII-invalid → `#`).
///
/// Template literal text is never sanitized by yt-dlp and is left alone
/// here too; the '%' guard in the caller keeps preview text visible.
fn yt_dlp_value_sanitize(value: &str) -> String {
    #[cfg(windows)]
    {
        sanitize_filename_yt_dlp_windows(value)
    }
    #[cfg(not(windows))]
    {
        value.replace('/', "\u{29F8}").replace('\0', "")
    }
}

/// Windows path layer: `_sanitize_path_parts`' per-segment rewrite — each
/// of `/ < > : " \ | ? *` becomes `#`, and one trailing whitespace or dot
/// becomes `#` (`asdf...` → `asdf..#`). The '.'/'..' segment drop/pop of
/// that function is unreachable here: validate rejects literal dot
/// segments, and substituted values cannot contain '/' (sanitized above).
fn yt_dlp_path_layer(segment: &str) -> String {
    #[cfg(windows)]
    {
        let mut out: String = segment
            .chars()
            .map(|c| {
                if matches!(c, '/' | '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*') {
                    '#'
                } else {
                    c
                }
            })
            .collect();
        // `[\s.]$`: a single trailing whitespace or dot becomes '#'.
        let needs_fix = out
            .chars()
            .last()
            .is_some_and(|c| c.is_whitespace() || c == '.');
        if needs_fix {
            out.pop();
            out.push('#');
        }
        out
    }
    #[cfg(not(windows))]
    {
        segment.to_string()
    }
}

/// Port of `yt_dlp.utils.sanitize_filename` (2026.11.23) with
/// `restricted=False, is_id=NO_DEFAULT` — the new rules Windows applies to
/// every substituted field value. Verified against the shipped wheel's own
/// outputs (golden tests below). The `if not is_id` tail of the original
/// (`__` collapse, `'_'` strip, `'.'` strip) does not run on this default
/// path, so it is not ported.
#[cfg(windows)]
fn sanitize_filename_yt_dlp_windows(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let marked = collapse_timestamp_colons(s);
    let mut marked: String = {
        let mut out = String::with_capacity(marked.len() * 2);
        for c in marked.chars() {
            out.push_str(&replace_insane_windows(c));
        }
        out
    };
    marked = collapse_repeated_markers(&marked);
    marked = strip_marker_edges(&marked);
    let out = marked.replace('\0', "");
    if out.is_empty() { "_".into() } else { out }
}

/// `re.sub(r'[0-9]+(?::[0-9]+)+', ...)` — colons inside digit:digit:digit
/// timestamp runs become '_' (1:23:45 → 1_23_45), before the per-char pass.
#[cfg(windows)]
fn collapse_timestamp_colons(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let mut k = j;
            let mut groups = 0;
            while k < b.len() && b[k] == ':' {
                let mut m = k + 1;
                let mut digits = 0;
                while m < b.len() && b[m].is_ascii_digit() {
                    m += 1;
                    digits += 1;
                }
                if digits == 0 {
                    break;
                }
                k = m;
                groups += 1;
            }
            if groups > 0 {
                for &c in &b[start..k] {
                    if c == ':' {
                        out.push('_');
                    } else {
                        out.push(c);
                    }
                }
                i = k;
                continue;
            }
            for &c in &b[start..j] {
                out.push(c);
            }
            i = j;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// `replace_insane` for `restricted=False, is_id=NO_DEFAULT`: the full-width
/// branch catches all of `" * : < > ? | / \` first, so the later `?`/`"`/
/// `:`/`\/|*<>` branches are unreachable and only the control-char deletion
/// after them still fires. `\n` becomes a NUL marker + space, which the
/// marker phases below collapse and strip.
#[cfg(windows)]
fn replace_insane_windows(c: char) -> String {
    if c == '\n' {
        return "\0 ".into();
    }
    if matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '|' | '/' | '\\') {
        return match c {
            '/' => "\u{29F8}".into(),
            '\\' => "\u{29F9}".into(),
            other => char::from_u32(other as u32 + 0xFEE0)
                .map(String::from)
                .unwrap_or_else(|| other.to_string()),
        };
    }
    if (c as u32) < 32 || (c as u32) == 127 {
        return String::new();
    }
    c.to_string()
}

/// `re.sub(r'(\0.)(?:(?=\1)..)+', r'\1')` — a run of identical NUL+char
/// marker pairs collapses to its first pair.
#[cfg(windows)]
fn collapse_repeated_markers(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\0' && i + 1 < chars.len() {
            let (a, b) = (chars[i], chars[i + 1]);
            out.push(a);
            out.push(b);
            i += 2;
            while i + 1 < chars.len() && chars[i] == a && chars[i + 1] == b {
                i += 2;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// `re.sub(r'^\0.{STRIP_RE}|{STRIP_RE}\0.$', '')` with
/// `STRIP_RE = (?:\0.|[ _-])*` — marker pairs and plain `[ _-]` runs are
/// stripped from the ends, behind (or ahead of) a marker pair.
#[cfg(windows)]
fn strip_marker_edges(s: &str) -> String {
    let mut chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 && chars[0] == '\0' {
        let mut i = 2;
        loop {
            if i + 1 < chars.len() && chars[i] == '\0' {
                i += 2;
            } else if i < chars.len() && (chars[i] == ' ' || chars[i] == '_' || chars[i] == '-') {
                i += 1;
            } else {
                break;
            }
        }
        chars.drain(..i);
    }
    let n = chars.len();
    if n >= 2 && chars[n - 2] == '\0' {
        let mut end = n - 2;
        loop {
            if end >= 2 && chars[end - 2] == '\0' {
                end -= 2;
            } else if end > 0
                && (chars[end - 1] == ' ' || chars[end - 1] == '_' || chars[end - 1] == '-')
            {
                end -= 1;
            } else {
                break;
            }
        }
        chars.truncate(end);
    }
    chars.into_iter().collect()
}

/// Insert ` (n)` before the `.` of the last `%(ext|default)SPEC` token, or
/// append ` (n)` when the template has no such token behind a `.`. The token
/// is read the way [`substitute_fields`] reads it, so the copy number lands
/// before the extension whatever form the `ext` token takes. Only a token
/// behind a `.` becomes the file's extension; otherwise the number is
/// appended, as `download::copy_numbered_rel` does for a path without one.
/// Only the last `/` segment is searched: it names the file, and the
/// segments before it name directories (`dir.%(ext)s/%(title)s` is the file
/// `%(title)s` inside the directory `dir.mp4`).
pub fn with_copy_suffix(template: &str, n: u32) -> String {
    let file_start = template.rfind('/').map_or(0, |i| i + 1);
    let (dirs, file) = template.split_at(file_start);
    let numbered = match last_ext_token_start(file) {
        Some(start) if start > 0 && file.as_bytes()[start - 1] == b'.' => {
            format!("{} ({}){}", &file[..start - 1], n, &file[start - 1..])
        }
        _ => format!("{file} ({n})"),
    };
    format!("{dirs}{numbered}")
}

/// Byte offset of the last token [`substitute_fields`] expands with the
/// extension: `%(`, the text up to the first `)` with no `>` in it, and the
/// field before any `|default` equal to `ext`.
fn last_ext_token_start(template: &str) -> Option<usize> {
    let bytes = template.as_bytes();
    (0..bytes.len().saturating_sub(2)).rev().find(|&i| {
        bytes[i] == b'%'
            && bytes[i + 1] == b'('
            && template[i + 2..].find(')').is_some_and(|close| {
                let inner = &template[i + 2..i + 2 + close];
                !inner.contains('>') && inner.split('|').next() == Some("ext")
            })
    })
}

fn any_ext_exists(
    save_dir: &Path,
    template: &str,
    title: &str,
    id: &str,
    uploader: &str,
    page_index: u32,
    audio_format: Option<&str>,
) -> bool {
    conflict_exts(audio_format).iter().any(|ext| {
        let rel = preview_filename(template, title, id, uploader, ext, page_index);
        save_dir.join(rel).is_file()
    })
}

/// Return `template` if free; otherwise the smallest `with_copy_suffix(template, n)` that is free.
pub fn next_available_output_template(
    save_dir: &Path,
    template: &str,
    title: &str,
    id: &str,
    uploader: &str,
    page_index: u32,
    audio_format: Option<&str>,
) -> String {
    if !any_ext_exists(
        save_dir,
        template,
        title,
        id,
        uploader,
        page_index,
        audio_format,
    ) {
        return template.to_string();
    }
    for n in 1u32..=10_000 {
        let candidate = with_copy_suffix(template, n);
        if !any_ext_exists(
            save_dir,
            &candidate,
            title,
            id,
            uploader,
            page_index,
            audio_format,
        ) {
            return candidate;
        }
    }
    with_copy_suffix(template, 10_001)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::fs;

    fn sample_local() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2024, 1, 1, 12, 0, 0)
            .single()
            .expect("valid local datetime")
    }

    #[test]
    fn template_has_video_identity_requires_the_id_token() {
        assert!(template_has_video_identity("%(title)s [%(id)s].%(ext)s"));
        assert!(template_has_video_identity(
            "%(uploader)s/%(id)s-%(title)s.%(ext)s"
        ));
        assert!(!template_has_video_identity("%(title)s.%(ext)s"));
        assert!(!template_has_video_identity(
            "%(uploader)s/%(title)s.%(ext)s"
        ));
        assert!(!template_has_video_identity(
            "%(title)s [P%(playlist_index)s].%(ext)s"
        ));
        assert!(
            !template_has_video_identity("%%(id)s.%(ext)s"),
            "an escaped pair is literal text, not the id token"
        );
        assert!(template_has_video_identity("%%%(id)s.%(ext)s"));
    }

    /// A trailing separator names a directory, not a file: yt-dlp cannot
    /// deliver it, and the preview of the empty last segment would diverge
    /// from the copy numbering appended to the template's end.
    #[test]
    fn validate_output_template_rejects_a_trailing_separator() {
        for template in [
            "demo/",
            "%(title)s/",
            "%(uploader)s\\",
            "dir/%(title)s/",
            "%(timestamp>%Y/)s",
            "%(upload_date>%Y\\)s",
        ] {
            assert_eq!(
                validate_output_template(template).unwrap_err(),
                "文件名模板不能以路径分隔符结尾",
                "{template}"
            );
        }
        // The path-shape checks keep precedence over the trailing rule.
        assert_eq!(
            validate_output_template("/").unwrap_err(),
            "文件名模板不能使用绝对路径"
        );
        assert_eq!(
            validate_output_template("%(timestamp>/tmp/)s").unwrap_err(),
            "文件名模板不能使用绝对路径"
        );
        assert_eq!(
            validate_output_template("../").unwrap_err(),
            "文件名模板不能包含相对路径段（. 或 ..）"
        );
        assert!(validate_output_template("dir/%(title)s").is_ok());
    }

    #[test]
    fn with_copy_suffix_inserts_before_ext_token() {
        assert_eq!(
            with_copy_suffix("%(title)s [%(id)s].%(ext)s", 1),
            "%(title)s [%(id)s] (1).%(ext)s"
        );
        assert_eq!(
            with_copy_suffix("%(title)s [%(id)s].%(ext)s", 2),
            "%(title)s [%(id)s] (2).%(ext)s"
        );
    }

    /// The `ext` token is located through the tokenizer, not a literal
    /// `.%(ext)s`, so any `%(ext|default)SPEC` form keeps the extension last.
    #[test]
    fn with_copy_suffix_inserts_before_the_ext_token_in_any_form() {
        for (template, expected) in [
            (
                "%(title)s [%(id)s].%(ext|mp4)s",
                "%(title)s [%(id)s] (1).%(ext|mp4)s",
            ),
            ("%(title)s.%(ext|NA)s", "%(title)s (1).%(ext|NA)s"),
        ] {
            assert_eq!(with_copy_suffix(template, 1), expected, "{template}");
        }
        // No token behind a `.`: no extension to keep last, so append.
        for template in ["%(title)s.mp4", "%(title)s%(ext)s"] {
            assert_eq!(
                with_copy_suffix(template, 3),
                format!("{template} (3)"),
                "{template}"
            );
        }
    }

    /// yt-dlp splits the output on '/': `dir.%(ext)s/%(title)s` is the file
    /// `%(title)s` inside the directory `dir.mp4` (verified against the pinned
    /// 2026.12.12 build), so the copy number belongs to the file name and
    /// never to a directory.
    #[test]
    fn with_copy_suffix_numbers_the_last_segment_only() {
        for (template, expected) in [
            ("dir.%(ext)s/%(title)s", "dir.%(ext)s/%(title)s (1)"),
            (
                "%(uploader)s/%(title)s.%(ext)s",
                "%(uploader)s/%(title)s (1).%(ext)s",
            ),
            (
                "%(uploader)s/%(title)s [%(id)s].%(ext|mp4)s",
                "%(uploader)s/%(title)s [%(id)s] (1).%(ext|mp4)s",
            ),
            ("%(id)s/%(ext)s", "%(id)s/%(ext)s (1)"),
            ("%(title)s.%(ext)s", "%(title)s (1).%(ext)s"),
        ] {
            assert_eq!(with_copy_suffix(template, 1), expected, "{template}");
        }
    }

    /// Skip-existing and save-as-copy numbering predict the copy inside the
    /// directory, where yt-dlp writes it.
    #[test]
    fn next_available_numbers_the_copy_in_the_last_segment() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("dir.mp4")).unwrap();
        fs::write(dir.path().join("dir.mp4").join("demo [BV1]"), b"x").unwrap();
        let template = "dir.%(ext)s/%(title)s [%(id)s]";

        let taken =
            next_available_output_template(dir.path(), template, "demo", "BV1", "", 1, None);

        assert_eq!(taken, "dir.%(ext)s/%(title)s [%(id)s] (1)");
        assert_eq!(
            preview_filename(&taken, "demo", "BV1", "", "mp4", 1),
            "dir.mp4/demo [BV1] (1)"
        );
    }

    /// Save-as-copy numbering with a default `ext` form: the existing file
    /// is seen through the preview and the copy keeps its extension last.
    #[test]
    fn next_available_numbers_a_copy_before_a_default_ext_token() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("demo [BV1].webm"), b"x").unwrap();
        let template = "%(title)s [%(id)s].%(ext|mp4)s";

        let taken =
            next_available_output_template(dir.path(), template, "demo", "BV1", "", 1, None);

        assert_eq!(taken, "%(title)s [%(id)s] (1).%(ext|mp4)s");
        assert_eq!(
            preview_filename(&taken, "demo", "BV1", "", "webm", 1),
            "demo [BV1] (1).webm"
        );
    }

    #[test]
    fn next_available_skips_occupied_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        fs::write(base.join("demo [BV1].mp4"), b"x").unwrap();
        fs::write(base.join("demo [BV1] (1).mp4"), b"x").unwrap();
        let tmpl = next_available_output_template(
            base,
            "%(title)s [%(id)s].%(ext)s",
            "demo",
            "BV1",
            "",
            1,
            None,
        );
        assert_eq!(tmpl, "%(title)s [%(id)s] (2).%(ext)s");
    }

    #[test]
    fn next_available_returns_base_when_free() {
        let dir = tempfile::tempdir().unwrap();
        let tmpl = next_available_output_template(
            dir.path(),
            "%(title)s [%(id)s].%(ext)s",
            "demo",
            "BV9",
            "",
            1,
            None,
        );
        assert_eq!(tmpl, "%(title)s [%(id)s].%(ext)s");
    }

    #[test]
    fn next_available_audio_ignores_existing_video_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("demo [BV1].mp4"), b"x").unwrap();
        let tmpl = next_available_output_template(
            dir.path(),
            "%(title)s [%(id)s].%(ext)s",
            "demo",
            "BV1",
            "",
            1,
            Some("m4a"),
        );
        assert_eq!(tmpl, "%(title)s [%(id)s].%(ext)s");
    }

    #[test]
    fn next_available_audio_ignores_other_container_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("demo [BV1].m4a"), b"x").unwrap();
        // An existing .m4a must not count as a copy of a new .mp3.
        let tmpl = next_available_output_template(
            dir.path(),
            "%(title)s [%(id)s].%(ext)s",
            "demo",
            "BV1",
            "",
            1,
            Some("mp3"),
        );
        assert_eq!(tmpl, "%(title)s [%(id)s].%(ext)s");
    }

    /// B16: the old nine-character mapping is gone. This pins the new
    /// prediction for an illegal-char title end to end (platform-split:
    /// unix keeps them verbatim, Windows maps to full-width twins — the
    /// char-level golden tests pin the layers).
    #[cfg(not(windows))]
    #[test]
    fn strips_illegal_path_chars() {
        let name = preview_filename_at(
            "%(title)s.mp4",
            "a/b:c*d?.mp4",
            "BV1xx",
            "UP",
            "mp4",
            1,
            &sample_local(),
        );
        assert_eq!(name, "a\u{29F8}b:c*d?.mp4.mp4");
    }

    #[test]
    fn guard_dot_segment_neutralizes_escape_segments() {
        assert_eq!(guard_dot_segment(".."), "_");
        assert_eq!(guard_dot_segment("."), "_");
        assert_eq!(guard_dot_segment(""), "_");
        assert_eq!(guard_dot_segment("title"), "title");
    }

    /// B16 golden: the Windows value layer against the shipped yt-dlp
    /// 2026.11.23 wheel — `sanitize_filename(s, restricted=False)` (the
    /// default `is_id=NO_DEFAULT` new rules). Full-width mapping for
    /// `" * : < > ? | / \`, `\n` → space through the NUL-marker dance,
    /// other control chars and 127 deleted, timestamp colons → '_', and —
    /// confirmed against the wheel — NO trailing strip, NO `__` collapse on
    /// this default path. This test is the Windows CI lane's witness.
    #[cfg(windows)]
    #[test]
    fn windows_value_layer_matches_the_pinned_yt_dlp() {
        let golden = [
            ("a?b", "a？b"),
            ("a\"b", "a＂b"),
            ("a:b", "a：b"),
            ("a<b>c|d*e\\f/g", "a＜b＞c｜d＊e⧹f⧸g"),
            ("line1\nline2", "line1 line2"),
            ("a\u{1}b", "ab"),
            ("a\u{7f}b", "ab"),
            ("a\tb", "ab"),
            ("1:23:45", "1_23_45"),
            ("测试？标题", "测试？标题"),
            ("", ""),
            ("trailing..", "trailing.."),
            ("a__b", "a__b"),
            (".dotfile", ".dotfile"),
        ];
        for (input, expected) in golden {
            assert_eq!(
                sanitize_filename_yt_dlp_windows(input),
                expected,
                "input {input:?}"
            );
        }
    }

    /// B16 golden: the Windows path layer against `_sanitize_path_parts`
    /// (`sanitize_path(force=True)` per segment) — ASCII-invalid chars and
    /// one trailing whitespace/dot become '#'.
    #[cfg(windows)]
    #[test]
    fn windows_path_layer_matches_the_pinned_yt_dlp() {
        let golden = [
            ("tail. ", "tail.#"),
            ("trailing..", "trailing.#"),
            ("a<b", "a#b"),
            ("a  b.", "a  b#"),
            ("normal", "normal"),
        ];
        for (input, expected) in golden {
            assert_eq!(yt_dlp_path_layer(input), expected, "input {input:?}");
        }
    }

    /// B16: the non-Windows value layer touches only '/' (→ U+29F8, the big
    /// solidus yt-dlp itself writes on macOS/Linux) and NULs. Everything a
    /// Unix filesystem accepts — '?', '"', ':' — survives verbatim, exactly
    /// as yt-dlp's plain default path leaves it.
    #[cfg(not(windows))]
    #[test]
    fn unix_value_layer_leaves_unix_legal_characters_alone() {
        assert_eq!(yt_dlp_value_sanitize("你好/世界"), "你好\u{29F8}世界");
        assert_eq!(yt_dlp_value_sanitize("a?b:\"c|d*e"), "a?b:\"c|d*e");
        assert_eq!(yt_dlp_value_sanitize("a\0b"), "ab");
    }

    #[test]
    fn validate_output_template_rejects_parent_segments() {
        assert!(validate_output_template("../../%(title)s.%(ext)s").is_err());
        assert!(validate_output_template("%(uploader)s/../%(title)s.%(ext)s").is_err());
        assert!(validate_output_template("/virtual/%(title)s.%(ext)s").is_err());
        assert!(validate_output_template("C:/virtual/%(title)s.%(ext)s").is_err());
        assert!(validate_output_template("\\\\virtual\\share\\%(title)s.%(ext)s").is_err());
        assert!(validate_output_template("%(title)s [%(id)s].%(ext)s").is_ok());
        assert!(validate_output_template("%(uploader)s/%(title)s.%(ext)s").is_ok());
    }

    /// The separator split above cannot see yt-dlp's template syntax: to it
    /// `%(playlist_index|..)s` is one segment, but yt-dlp resolves it to `..`
    /// for a single-part video. Verified against the pinned 2026.08.19 build —
    /// the file landed two levels above the work directory. So the fields
    /// themselves are allowlisted, and a `>` format may not smuggle `..`
    /// either: the app bakes it to a literal before yt-dlp runs.
    /// The `>` format is baked to a literal before the template reaches
    /// yt-dlp, so a separator inside it supplies a prefix the checks on the
    /// raw template never see: `%(timestamp>/tmp/evil)s_…` bakes to
    /// `/tmp/evil_…`, and `output_dir.join` discards the work directory
    /// entirely for an absolute argument.
    #[test]
    fn validate_output_template_rejects_a_format_that_bakes_absolute() {
        for template in [
            "%(timestamp>/tmp/evil)s_%(title)s.%(ext)s",
            "%(upload_date>C:/evil)s_%(title)s.%(ext)s",
            "%(timestamp>\\\\server\\share\\x)s.%(ext)s",
        ] {
            assert!(
                validate_output_template(template).is_err(),
                "should have been rejected: {template}"
            );
        }
    }

    /// The same check must not take away date subdirectories, which are the
    /// reason a `>` format is allowed to contain a separator at all.
    #[test]
    fn validate_output_template_keeps_a_relative_date_subdirectory() {
        assert!(validate_output_template("%(timestamp>%Y/%m)s/%(title)s.%(ext)s").is_ok());
        assert!(validate_output_template("%(upload_date>%Y-%m-%d)s_%(title)s.%(ext)s").is_ok());
    }

    #[test]
    fn validate_output_template_rejects_fields_yt_dlp_would_expand() {
        for template in [
            "%(playlist_index|..)s/%(playlist_index|..)s/x.%(ext)s",
            "%(nonexist|..)s/x.%(ext)s",
            "%(timestamp>..)s/x.%(ext)s",
            "%(id)s/%(title|..)s.%(ext)s",
        ] {
            assert!(
                validate_output_template(template).is_err(),
                "should have been rejected: {template}"
            );
        }
    }

    #[test]
    fn validate_output_template_keeps_the_fields_the_app_substitutes() {
        for template in [
            "%(title)s.%(ext)s",
            "%(uploader)s/%(title)s [%(id)s].%(ext)s",
            "%(playlist_index)03d_%(title)s.%(ext)s",
            "%(upload_date)s_%(title)s.%(ext)s",
            "%(timestamp>%Y-%m-%d)s/%(title)s.%(ext)s",
            "%(release_timestamp>%Y%m%d)s-%(title)s.%(ext)s",
            // A default value is ordinary template text, and a harmless one
            // stays available — only the escaping ones are refused.
            "%(playlist_index|0)03d_%(title)s.%(ext)s",
            "%(playlist_index|unknown)s-%(title)s.%(ext)s",
        ] {
            assert!(
                validate_output_template(template).is_ok(),
                "should have been accepted: {template}"
            );
        }
    }

    /// A `>` spec chrono cannot parse must be refused with Chinese copy:
    /// `to_string()` on a failed `DelayedFormat` panics, and save_settings and
    /// preview_name are sync commands. A template that reaches the bake
    /// anyway must keep its token instead of panicking.
    #[test]
    fn an_unparseable_datetime_format_is_rejected_instead_of_panicking() {
        for template in [
            "%(timestamp>%)s_%(title)s.%(ext)s",
            "%(timestamp>%N)s_%(title)s.%(ext)s",
            "%(timestamp>%E)s_%(title)s.%(ext)s",
            "%(epoch>%.4f)s_%(title)s.%(ext)s",
            "%(timestamp>%Y%(id)s)s_%(title)s.%(ext)s",
            "%(timestamp|0>%)s_%(title)s.%(ext)s",
        ] {
            let err = validate_output_template(template).unwrap_err();
            assert!(err.contains("日期格式无效"), "{template}: {err}");
            assert_eq!(
                bake_local_datetime_tokens(template, &sample_local()),
                template,
                "{template}: an unparseable token must not be expanded"
            );
            let preview =
                preview_filename_at(template, "t", "BV1", "up", "mp4", 1, &sample_local());
            assert!(
                preview.contains("%(timestamp") || preview.contains("%(epoch"),
                "{template}: the unparseable token must stay visible, saw {preview}"
            );
        }
    }

    /// A `>` token ends at the first `)` followed by `s`, so its chrono
    /// format may contain parentheses. yt-dlp cannot expand such a token (it
    /// ends every token at the first `)` and refuses the template with a
    /// KeyError), so it has to be baked.
    #[test]
    fn a_parenthesized_datetime_format_bakes() {
        let template = "%(timestamp>%Y-%m-%d (%H-%M))s_%(title)s.%(ext)s";
        assert!(validate_output_template(template).is_ok());
        assert_eq!(
            bake_local_datetime_tokens(template, &sample_local()),
            "2024-01-01 (12-00)_%(title)s.%(ext)s"
        );
        assert_eq!(
            preview_filename_at(template, "t", "BV1", "up", "mp4", 1, &sample_local()),
            "2024-01-01 (12-00)_t.mp4"
        );
    }

    /// A `>` token that only looks closed — `%(timestamp>%Y)%(id)s)s`, where
    /// the `)s` belongs to the next token — reads as the format `%Y)%(id`.
    /// yt-dlp refuses it with a KeyError (it never formats a `>` token), so
    /// chrono rejects it at save time instead of every download failing.
    #[test]
    fn a_gt_token_closed_only_by_a_nested_token_is_rejected() {
        let template = "%(timestamp>%Y)%(id)s)s_%(title)s.%(ext)s";
        let err = validate_output_template(template).unwrap_err();
        assert!(err.contains("日期格式无效"), "{err}");
        assert_eq!(
            bake_local_datetime_tokens(template, &sample_local()),
            template
        );
    }

    /// Validation reads the `)s` boundary as well: a format that is valid up
    /// to the inner `)` but invalid between it and the `)s` (`%N` after the
    /// parentheses) is refused, so the format checked is exactly the format
    /// the bake renders. Reading only up to the first `)` would accept it,
    /// and the bake would then leave the token verbatim for yt-dlp to refuse.
    #[test]
    fn validation_reads_the_same_gt_boundary_as_the_bake() {
        let template = "%(timestamp>%Y (%s)%N)s_%(title)s.%(ext)s";
        let err = validate_output_template(template).unwrap_err();
        assert!(err.contains("日期格式无效"), "{err}");
    }

    /// Validation and the bake share the token boundary, so every `>` token
    /// validation accepts on a baked field is baked: none is left verbatim
    /// for yt-dlp, which refuses it.
    #[test]
    fn every_accepted_datetime_format_bakes_completely() {
        for template in [
            "%(timestamp>%Y-%m-%d)s_%(title)s.%(ext)s",
            "%(timestamp>%Y-%m-%d (%H-%M))s_%(title)s.%(ext)s",
            "%(timestamp>%Y/%m)s/%(title)s.%(ext)s",
            "%(upload_date>%Y%m%d)s_%(title)s.%(ext)s",
            "%(release_timestamp>%Y%m%d)s_%(title)s.%(ext)s",
            "%(epoch>%Y-%m-%dT%H-%M-%S)s_%(title)s.%(ext)s",
            "%(timestamp>%%)s_%(title)s.%(ext)s",
            "%(timestamp>%.3f)s_%(title)s.%(ext)s",
            "%(timestamp|0>%Y-%m-%d)s_%(title)s.%(ext)s",
            "%(timestamp|0>%Y-%m-%d (%H))s_%(title)s.%(ext)s",
        ] {
            assert!(validate_output_template(template).is_ok(), "{template}");
            let baked = bake_local_datetime_tokens(template, &sample_local());
            for token in [">", "|"] {
                for field in BAKED_DATETIME_FIELDS {
                    assert!(
                        !baked.contains(&format!("%({field}{token}")),
                        "{template}: baked to {baked}"
                    );
                }
            }
        }
    }

    /// A spec chrono parses but cannot format on a `DateTime<Local>` (`%#z`
    /// yields a parse-only item) must be refused like an unparseable one:
    /// the bake cannot render it and yt-dlp refuses the unbaked token.
    #[test]
    fn a_datetime_format_that_parses_but_fails_to_render_is_rejected() {
        for fmt in ["%#z", "%Y %#z"] {
            assert!(
                chrono_parses(fmt),
                "{fmt}: the premise is a spec chrono parses"
            );
            assert!(
                format_datetime(&sample_local(), fmt).is_none(),
                "{fmt}: chrono must fail to render it on a local timestamp"
            );
            let template = format!("%(timestamp>{fmt})s_%(title)s.%(ext)s");
            let err = validate_output_template(&template).unwrap_err();
            assert!(err.contains("日期格式无效"), "{template}: {err}");
            assert_eq!(
                bake_local_datetime_tokens(&template, &sample_local()),
                template
            );
        }
    }

    #[test]
    fn a_parseable_datetime_format_is_kept() {
        for template in [
            "%(timestamp>%Y-%m-%d)s_%(title)s.%(ext)s",
            "%(timestamp>%.3f)s_%(title)s.%(ext)s",
            "%(timestamp>%%)s_%(title)s.%(ext)s",
            "%(release_timestamp>%Y%m%d)s-%(title)s.%(ext)s",
            "%(timestamp|0>%Y-%m-%d)s_%(title)s.%(ext)s",
            "%(timestamp|0>%Y (%H))s_%(title)s.%(ext)s",
        ] {
            assert!(
                validate_output_template(template).is_ok(),
                "should have been accepted: {template}"
            );
        }
        assert_eq!(
            bake_local_datetime_tokens("%(timestamp>%%)s_%(title)s.%(ext)s", &sample_local()),
            "%%_%(title)s.%(ext)s"
        );
    }

    /// yt-dlp reads the text after a `|default` as part of the default and
    /// ends every token at the first `)` (verified against the pinned
    /// 2026.12.12 build: `%(timestamp|0>%Y)s` names the file with the raw
    /// epoch, `%(timestamp|0>%Y (%H))s` is a KeyError). The bake always has a
    /// value, so the default is dropped and the token is baked like the plain
    /// form.
    #[test]
    fn a_gt_format_after_a_default_is_baked_like_the_plain_form() {
        let template = "%(timestamp|0>%Y-%m-%d (%H-%M))s_%(title)s.%(ext)s";
        assert!(validate_output_template(template).is_ok());
        assert_eq!(
            bake_local_datetime_tokens(template, &sample_local()),
            "2024-01-01 (12-00)_%(title)s.%(ext)s"
        );
        assert_eq!(
            preview_filename_at(template, "t", "BV1", "up", "mp4", 1, &sample_local()),
            "2024-01-01 (12-00)_t.mp4"
        );
        let template = "%(release_timestamp|20000101>%Y%m%d)s-%(title)s.%(ext)s";
        assert!(validate_output_template(template).is_ok());
        assert_eq!(
            bake_local_datetime_tokens(template, &sample_local()),
            "20240101-%(title)s.%(ext)s"
        );
    }

    /// A `>` format on a field the bake does not expand reaches yt-dlp
    /// verbatim, where it is wrong (verified against the pinned 2026.12.12
    /// build: `%(title>%Y)s` names the file `NA`). It is refused like a field
    /// the app does not substitute, default or not.
    #[test]
    fn a_gt_format_on_a_field_the_bake_does_not_expand_is_rejected() {
        for template in [
            "%(title>%Y)s_%(title)s.%(ext)s",
            "%(ext>s)s_%(title)s.%(ext)s",
            "%(playlist_index|0>%Y)s_%(title)s.%(ext)s",
            "%(uploader|up>%Y-%m-%d)s/%(title)s.%(ext)s",
        ] {
            let err = validate_output_template(template).unwrap_err();
            assert!(err.contains("不支持字段"), "{template}: {err}");
            assert_eq!(
                bake_local_datetime_tokens(template, &sample_local()),
                template,
                "{template}: a token yt-dlp refuses is not baked either"
            );
        }
    }

    /// A literal `%` a `>` format renders is doubled for yt-dlp, which reads
    /// a lone `%` as the start of a token or an escape (verified against the
    /// pinned 2026.12.12 build: `%(timestamp>%%(x)s` reaches it as `%(x_…`
    /// and is refused with "stray % or incomplete format key", while `%%(x`
    /// names `%(x`). A re-bake leaves the pair alone, so pause/resume keeps
    /// the name.
    #[test]
    fn a_baked_literal_percent_is_escaped_for_yt_dlp() {
        for (template, baked) in [
            ("%(timestamp>%%)s_%(title)s.%(ext)s", "%%_%(title)s.%(ext)s"),
            (
                "%(timestamp>%%(x)s_%(title)s.%(ext)s",
                "%%(x_%(title)s.%(ext)s",
            ),
            (
                "%(timestamp|0>50%%%Y)s_%(title)s.%(ext)s",
                "50%%2024_%(title)s.%(ext)s",
            ),
        ] {
            assert!(validate_output_template(template).is_ok(), "{template}");
            let once = bake_local_datetime_tokens(template, &sample_local());
            assert_eq!(once, baked, "{template}");
            assert_eq!(
                bake_local_datetime_tokens(&once, &sample_local()),
                once,
                "{template}: a second bake must keep the escaped pair"
            );
        }
    }

    /// yt-dlp collapses every `%%` pair to one `%` and starts no token after
    /// an escaped `%` (verified against the pinned 2026.12.12 build). The
    /// preview predicts the same name, so skip-existing and the copy
    /// numbering see the file yt-dlp wrote.
    #[test]
    fn preview_collapses_literal_percent_pairs_like_yt_dlp() {
        let when = sample_local();
        let cases = [
            ("100%% %(title)s.%(ext)s", "100% T.mp4"),
            ("50%%x%(title)s.%(ext)s", "50%xT.mp4"),
            ("100% %(title)s.%(ext)s", "100% T.mp4"),
            ("%%(title)s.%(ext)s", "%(title)s.mp4"),
            ("%%%(title)s.%(ext)s", "%T.mp4"),
            ("%%%%(title)s.%(ext)s", "%%(title)s.mp4"),
            ("%%%%%(title)s.%(ext)s", "%%T.mp4"),
            ("%(title)s.%%(ext)s", "T.%(ext)s"),
            ("%(timestamp>%%)s_%(title)s.%(ext)s", "%_T.mp4"),
            ("%(timestamp>%%(x)s_%(title)s.%(ext)s", "%(x_T.mp4"),
            (
                "%%(timestamp>%)s_%(title)s.%(ext)s",
                "%(timestamp>%)s_T.mp4",
            ),
        ];
        for (template, expected) in cases {
            assert_eq!(
                preview_filename_at(template, "T", "BV1", "up", "mp4", 2, &when),
                expected,
                "{template}"
            );
        }
    }

    /// Only the template text collapses its `%%` pairs: a substituted value
    /// is inserted as yt-dlp inserts it, so a title that itself contains or
    /// ends with a percent keeps every percent it brought.
    #[test]
    fn preview_leaves_percent_pairs_inside_field_values_alone() {
        let when = sample_local();
        let cases = [
            ("%(title)s.%(ext)s", "50%% off", "50%% off.mp4"),
            ("%(title)s %%.%(ext)s", "50%% off", "50%% off %.mp4"),
            ("%(title)s%%", "T%", "T%%"),
            ("%%%(title)s", "T%", "%T%"),
        ];
        for (template, title, expected) in cases {
            assert_eq!(
                preview_filename_at(template, title, "BV1", "up", "mp4", 2, &when),
                expected,
                "{template} with {title}"
            );
        }
    }

    /// A `%%(…)s` token is literal text for yt-dlp: it is neither checked as
    /// a field nor baked, whichever format it carries.
    #[test]
    fn an_escaped_token_is_text_not_a_field() {
        for template in [
            "%%(nonexist)s.%(ext)s",
            "%%(timestamp>%)s_%(title)s.%(ext)s",
            "%%(timestamp>%Y)s_%(title)s.%(ext)s",
            "%%(playlist_index)s_%(title)s.%(ext)s",
        ] {
            assert!(validate_output_template(template).is_ok(), "{template}");
            assert_eq!(
                bake_local_datetime_tokens(template, &sample_local()),
                template,
                "{template}: the bake must leave an escaped token alone"
            );
            assert_eq!(bake_page_index(template, 2), template, "{template}");
        }
        assert_eq!(
            preview_filename_at(
                "%%(timestamp>%Y)s_%(title)s.%(ext)s",
                "T",
                "BV1",
                "up",
                "mp4",
                2,
                &sample_local()
            ),
            "%(timestamp>%Y)s_T.mp4"
        );
        assert_eq!(
            bake_page_index("%%%(playlist_index)02d_%(title)s", 3),
            "%%03_%(title)s"
        );
    }

    /// The file yt-dlp named with one `%` is found through the `%%` template,
    /// so the copy is numbered instead of overwritten.
    #[test]
    fn next_available_sees_a_file_named_with_a_literal_percent() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("100% demo [BV1].mp4"), b"x").unwrap();
        let template = "100%% %(title)s [%(id)s].%(ext)s";

        let taken =
            next_available_output_template(dir.path(), template, "demo", "BV1", "", 1, None);

        assert_eq!(taken, "100%% %(title)s [%(id)s] (1).%(ext)s");
        assert_eq!(
            preview_filename(&taken, "demo", "BV1", "", "mp4", 1),
            "100% demo [BV1] (1).mp4"
        );
    }

    /// The preview and the skip-existing prediction share this expansion, so
    /// `%(field|default)` and the width/precision specs must render as the
    /// pinned yt-dlp does. Expected values are yt-dlp 2026.12.12
    /// `evaluate_outtmpl` output for title "T" and playlist_index 2.
    #[test]
    fn preview_expands_default_and_width_forms_like_yt_dlp() {
        let when = sample_local();
        // The padded value ends in a space, which the Windows path layer
        // turns into '#'.
        let left_padded = if cfg!(windows) { "T   #" } else { "T    " };
        let cases = [
            ("%(playlist_index|0)03d_%(title)s.%(ext)s", "002_T.mp4"),
            ("%(playlist_index)03d_%(title)s.%(ext)s", "002_T.mp4"),
            ("%(playlist_index)05d", "00002"),
            ("%(playlist_index)5d", "    2"),
            ("%(playlist_index|-1)03d", "002"),
            ("%(playlist_index)s", "2"),
            ("%(title|x)s.%(ext)s", "T.mp4"),
            ("%(title|x)5.1s", "    T"),
            ("%(title)-5s", left_padded),
            ("%(title).50s", "T"),
            ("%(title)d", "NA"),
            ("%(title|x)d", "x"),
            ("%(title)s [P%(playlist_index)s].%(ext)s", "T [P2].mp4"),
        ];
        for (template, expected) in cases {
            assert_eq!(
                preview_filename_at(template, "T", "BV1", "up", "mp4", 2, &when),
                expected,
                "{template}"
            );
        }
    }

    #[test]
    fn preview_keeps_specs_it_cannot_reproduce_visible() {
        let when = sample_local();
        for template in [
            "%(title)q",
            "%(title)r",
            "%(id)ld",
            "%(title)",
            "%(title&x|y)s",
            "%(title)99999999999999s",
            "%(playlist_index)99999999999999d",
            "%(playlist_index)99999999999999.5d",
            "%(playlist_index).99999999999999d",
            "%(title).99999999999999s",
        ] {
            assert_eq!(
                preview_filename_at(template, "T", "BV1", "up", "mp4", 2, &when),
                template,
                "{template}"
            );
        }
    }

    /// The width/precision bound is inclusive: the largest allowed value is
    /// still rendered the way yt-dlp renders it.
    #[test]
    fn preview_renders_width_and_precision_up_to_the_bound() {
        let when = sample_local();
        assert_eq!(
            preview_filename_at("%(title)4096s", "T", "BV1", "up", "mp4", 2, &when),
            format!("{}T", " ".repeat(4095))
        );
        assert_eq!(
            preview_filename_at("%(title)4097s", "T", "BV1", "up", "mp4", 2, &when),
            "%(title)4097s"
        );
        assert_eq!(
            preview_filename_at("%(playlist_index).4096d", "T", "BV1", "up", "mp4", 2, &when),
            format!("{}2", "0".repeat(4095))
        );
        assert_eq!(
            preview_filename_at("%(playlist_index).4097d", "T", "BV1", "up", "mp4", 2, &when),
            "%(playlist_index).4097d"
        );
    }

    /// The bake renders each spec form yt-dlp would turn into `NA` under
    /// `--no-playlist`, through the same field formatting the preview uses.
    #[test]
    fn bake_page_index_renders_each_spec_form() {
        assert_eq!(
            bake_page_index("%(title)s [P%(playlist_index)s].%(ext)s", 2),
            "%(title)s [P2].%(ext)s"
        );
        assert_eq!(
            bake_page_index("%(title)s [P%(playlist_index)02d].%(ext)s", 2),
            "%(title)s [P02].%(ext)s"
        );
        assert_eq!(
            bake_page_index("%(playlist_index)03d_%(title)s.%(ext)s", 12),
            "012_%(title)s.%(ext)s"
        );
        assert_eq!(
            bake_page_index("%(playlist_index|0)03d_%(title)s.%(ext)s", 2),
            "002_%(title)s.%(ext)s"
        );
    }

    /// Only the page token is touched: every other field stays for yt-dlp, a
    /// template without the token comes back as is, and a spec the bake
    /// cannot reproduce stays visible instead of predicting a wrong name.
    #[test]
    fn bake_page_index_leaves_every_other_token_alone() {
        let template = "%(uploader)s/%(title)s [%(id)s].%(ext)s";
        assert_eq!(bake_page_index(template, 3), template);
        let once = bake_page_index("%(title)s [P%(playlist_index)02d].%(ext)s", 3);
        assert_eq!(bake_page_index(&once, 3), once);
        assert_eq!(once, "%(title)s [P03].%(ext)s");
        assert_eq!(
            bake_page_index("%(playlist_index)>03s_%(title)s.%(ext)s", 2),
            "%(playlist_index)>03s_%(title)s.%(ext)s"
        );
    }

    /// The preview of the job template and the preview of the baked template
    /// (what yt-dlp receives) name the same file: the job template that
    /// `ensure_playlist_index_template` appends bakes to its own prediction.
    #[test]
    fn preview_agrees_with_the_baked_page_index() {
        let template = "%(title)s [P%(playlist_index)02d].%(ext)s";
        let baked = bake_page_index(template, 2);
        assert_eq!(baked, "%(title)s [P02].%(ext)s");
        assert_eq!(
            preview_filename(template, "T", "BV1", "up", "mp4", 2),
            "T [P02].mp4"
        );
        // No page token is left, so the preview's page argument is moot.
        assert_eq!(
            preview_filename(&baked, "T", "BV1", "up", "mp4", 9),
            "T [P02].mp4"
        );
    }

    /// Skip-existing and save-as-copy numbering predict through the same
    /// preview: a file yt-dlp named with a default/width token must be seen.
    #[test]
    fn next_available_sees_a_file_named_through_a_default_width_token() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("002 demo [BV1].mp4"), b"x").unwrap();
        let template = "%(playlist_index|0)03d %(title)s [%(id)s].%(ext)s";

        let taken =
            next_available_output_template(dir.path(), template, "demo", "BV1", "", 2, None);

        assert_eq!(taken, with_copy_suffix(template, 1));
    }

    #[test]
    fn preview_neutralizes_dot_title() {
        let name = preview_filename_at(
            "%(title)s/%(id)s.%(ext)s",
            "..",
            "BV1",
            "UP",
            "mp4",
            1,
            &sample_local(),
        );
        assert_eq!(name, "_/BV1.mp4");
    }

    #[test]
    fn previews_default_title_only_template() {
        let template = crate::models::AppSettings::default().filename_template;
        let name = preview_filename_at(
            &template,
            "你好/世界",
            "BV1xx",
            "UP",
            "mp4",
            1,
            &sample_local(),
        );
        // Both platforms map '/' in a title to U+29F8 (the big solidus):
        // yt-dlp's unix default replaces it explicitly, and the Windows
        // full-width table sends it to the same codepoint. The prediction
        // must match that, or skip-existing stat checks miss the file.
        assert_eq!(name, "你好\u{29F8}世界.mp4");
    }

    /// B16: unix-legal characters pass through untouched — the old
    /// nine-character mapping used to rewrite them into `_` and made the
    /// prediction diverge from yt-dlp's actual output (skip-existing then
    /// missed existing files). Windows output differs (full-width twins);
    /// pinned separately on the Windows lane.
    #[cfg(not(windows))]
    #[test]
    fn preview_keeps_unix_legal_title_characters_verbatim() {
        let name = preview_filename_at(
            "%(title)s.%(ext)s",
            "What? \"Is\" This: a|b<c>d*e",
            "BV1xx",
            "UP",
            "mp4",
            1,
            &sample_local(),
        );
        assert_eq!(name, "What? \"Is\" This: a|b<c>d*e.mp4");
    }

    #[test]
    fn supports_uploader_subdir_tokens() {
        let name = preview_filename_at(
            "%(uploader)s/%(title)s [%(id)s].%(ext)s",
            "t",
            "BV1",
            "Alice",
            "mp4",
            1,
            &sample_local(),
        );
        assert_eq!(name, "Alice/t [BV1].mp4");
    }

    #[test]
    fn bakes_timestamp_in_local_timezone_to_seconds() {
        let when = sample_local();
        let baked = bake_local_datetime_tokens(
            "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s [%(id)s].%(ext)s",
            &when,
        );
        assert_eq!(
            baked,
            format!(
                "{}_%(title)s [%(id)s].%(ext)s",
                when.format("%Y-%m-%dT%H-%M-%S")
            )
        );
        let name = preview_filename_at(
            "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s [%(id)s].%(ext)s",
            "示例",
            "BV1xx",
            "UP",
            "mp4",
            1,
            &when,
        );
        assert_eq!(
            name,
            format!("{}_示例 [BV1xx].mp4", when.format("%Y-%m-%dT%H-%M-%S"))
        );
    }

    #[test]
    fn bare_upload_date_defaults_to_local_seconds() {
        let when = sample_local();
        let baked = bake_local_datetime_tokens("%(upload_date)s_%(title)s.%(ext)s", &when);
        assert_eq!(
            baked,
            format!("{}_%(title)s.%(ext)s", when.format("%Y-%m-%dT%H-%M-%S"))
        );
    }

    #[test]
    fn bake_keeps_non_ascii_template_text_intact() {
        let when = sample_local();
        // 🎬/📼 are 4-byte UTF-8 sequences flanking the 3-byte CJK brackets.
        // Bake, the pause/resume re-bake, and preview all expand through the
        // same verbatim span copy in `expand_datetime_tokens`, so exercising
        // the widest literal width here covers the whole family (the old
        // byte-wise re-encode mangled 3-byte and 4-byte text alike).
        let template = "🎬【%(uploader)s】📼%(title)s.%(ext)s";
        assert_eq!(
            bake_local_datetime_tokens(template, &when),
            template,
            "token-free bake must be the identity, not a byte-wise re-encode"
        );
    }

    #[test]
    fn bake_is_idempotent_for_non_ascii_templates() {
        let when = sample_local();
        let template = "【%(uploader)s】%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s.%(ext)s";
        let once = bake_local_datetime_tokens(template, &when);
        let twice = bake_local_datetime_tokens(&once, &when);
        assert_eq!(
            once, twice,
            "bake(bake(x)) must equal bake(x) for CJK templates"
        );
        assert!(
            once.starts_with(&format!(
                "【%(uploader)s】{}",
                when.format("%Y-%m-%dT%H-%M-%S")
            )),
            "CJK text must survive baking verbatim: {once}"
        );

        // Pin the old byte-wise expansion: `out.push(bytes[i] as char)` mapped
        // each UTF-8 byte to a Latin-1 codepoint (视 → è§†), so a second pass
        // stacked another layer (Ã¨Â§Â†) and pause/resume renamed the file.
        // Replay that pass on the same input so the regression stays visible:
        // the old pass must disagree with itself, while the real bake above
        // agrees with itself.
        fn byte_wise_latin1(s: &str) -> String {
            s.bytes().map(|b| b as char).collect()
        }
        let mojibake_once = byte_wise_latin1(template);
        let mojibake_twice = byte_wise_latin1(&mojibake_once);
        assert_ne!(
            mojibake_once, mojibake_twice,
            "the old byte-wise expansion must stay non-idempotent to pin the regression"
        );
    }

    #[test]
    fn preview_keeps_non_ascii_template_text_intact() {
        let when = sample_local();
        let name = preview_filename_at(
            "【%(uploader)s】%(title)s.%(ext)s",
            "标题",
            "BV1xx",
            "UP主",
            "mp4",
            1,
            &when,
        );
        assert_eq!(name, "【UP主】标题.mp4");
    }
}
