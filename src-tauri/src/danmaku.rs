//! Bilibili danmaku XML → ASS subtitle conversion.
//!
//! Lane packing, ASS styles and the event layout are ported from danmu2ass
//! 0.2.1 (https://github.com/gwy15/danmu2ass, MIT License, Copyright (c) 2022
//! gwy15 — the license text is quoted in `THIRD_PARTY.md`), trimmed to the
//! Bilibili video XML path: quick-xml parsing, no CLI, no web UI, plain
//! `String` errors.

use std::cmp::Ordering;
use std::fmt::Write as _;

/// Output canvas width (PlayResX).
const WIDTH: u32 = 1280;
/// Output canvas height (PlayResY).
const HEIGHT: u32 = 720;
const FONT: &str = "黑体";
const FONT_SIZE: u32 = 25;
const LANE_SIZE: u32 = 32;
/// How long a rolling comment stays on screen, in seconds.
const DURATION: f64 = 15.0;
/// Fraction of the screen height rolling comments may occupy.
const FLOAT_PERCENTAGE: f64 = 0.5;
const WIDTH_RATIO: f64 = 1.2;
const HORIZONTAL_GAP: f64 = 20.0;
const OUTLINE: f64 = 0.8;
/// ASS alpha byte for 70% opacity: `(1 - 0.7) * 255` (0 = opaque in ASS).
const ALPHA: u8 = 76;
const BOLD: u8 = 0;
const TIME_OFFSET: f64 = 0.0;

/// 弹幕类型：滚动 / 底部 / 顶部 / 逆向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DanmuType {
    Float,
    Bottom,
    Top,
    Reverse,
}

impl DanmuType {
    fn from_xml_num(num: u32) -> Result<Self, String> {
        Ok(match num {
            1..=3 => DanmuType::Float,
            4 => DanmuType::Bottom,
            5 => DanmuType::Top,
            6 => DanmuType::Reverse,
            _ => return Err(format!("未知的弹幕类型: {num}")),
        })
    }
}

/// One parsed danmaku comment.
#[derive(Debug, Clone, PartialEq)]
struct Danmu {
    timeline_s: f64,
    content: String,
    kind: DanmuType,
    rgb: (u8, u8, u8),
}

impl Danmu {
    /// Pixel length: a full-width char counts 3/3, an ASCII char 2/3, scaled
    /// by `WIDTH_RATIO`.
    fn length(&self) -> f64 {
        let pts = FONT_SIZE
            * self
                .content
                .chars()
                .map(|ch| if ch.is_ascii() { 2 } else { 3 })
                .sum::<u32>()
            / 3;
        pts as f64 * WIDTH_RATIO
    }

    /// Parse the `p` attribute, e.g.
    /// `0.581,1,25,14893055,1647777083220,0,398452452,0`: time (s), mode
    /// (1–3 rolling, 4 bottom, 5 top, 6 reverse), font size (ignored — the
    /// canvas sets the font), colour (decimal RGB), timestamp, pool, uid,
    /// row id.
    fn from_xml_p_attr(p_attr: &str) -> Result<Self, String> {
        let mut iter = p_attr.split(',');
        let timeline_s: f64 = iter
            .next()
            .ok_or_else(|| "弹幕 p 属性缺少时间".to_string())?
            .parse()
            .map_err(|_| "弹幕 p 属性时间解析失败".to_string())?;
        if !timeline_s.is_finite() {
            return Err(format!("弹幕 p 属性时间不是有限数值: {timeline_s}"));
        }
        let mode: u32 = iter
            .next()
            .ok_or_else(|| "弹幕 p 属性缺少类型".to_string())?
            .parse()
            .map_err(|_| "弹幕 p 属性类型解析失败".to_string())?;
        let kind = DanmuType::from_xml_num(mode)?;
        let _fontsize: u32 = iter
            .next()
            .ok_or_else(|| "弹幕 p 属性缺少字号".to_string())?
            .parse()
            .map_err(|_| "弹幕 p 属性字号解析失败".to_string())?;
        let rgb: u32 = iter
            .next()
            .ok_or_else(|| "弹幕 p 属性缺少颜色".to_string())?
            .parse()
            .map_err(|_| "弹幕 p 属性颜色解析失败".to_string())?;
        if (rgb >> 24) != 0 {
            return Err(format!("弹幕 p 属性颜色超出 24 位: {rgb}"));
        }
        Ok(Self {
            timeline_s,
            content: String::new(),
            kind,
            rgb: (
                ((rgb >> 16) & 0xff) as u8,
                ((rgb >> 8) & 0xff) as u8,
                (rgb & 0xff) as u8,
            ),
        })
    }
}

/// Make danmaku text safe as an ASS event Text field: raw newlines/tabs
/// would break the line-based format, and braces start override blocks —
/// libass reads `\{` / `\}` back as literal braces.
fn sanitize_ass_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            _ => out.push(ch),
        }
    }
    out
}

/// Whether `other` can be launched in a lane last used by `self`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Collision {
    /// 会越来越远，可以直接发射。
    Separate,
    /// 时间够可以追上，但时间不够，可以直接发射。
    NotEnoughTime,
    /// 需要延迟这么多秒才可以避免碰撞。
    Collide { time_needed: f64 },
}

/// One on-screen lane's last comment.
#[derive(Debug, Clone)]
struct Lane {
    last_shoot_time: f64,
    last_length: f64,
}

impl Lane {
    fn draw(danmu: &Danmu) -> Self {
        Lane {
            last_shoot_time: danmu.timeline_s,
            last_length: danmu.length(),
        }
    }

    /// Port of danmu2ass `Lane::available_for`: whether this lane can launch
    /// `other`, and if not, how long to wait.
    fn available_for(&self, other: &Danmu) -> Collision {
        let t_total = DURATION;
        let w = WIDTH as f64;
        let gap = HORIZONTAL_GAP;
        let t1 = self.last_shoot_time;
        let t2 = other.timeline_s;
        let l1 = self.last_length;
        let l2 = other.length();
        let v1 = (w + l1) / t_total;
        let v2 = (w + l2) / t_total;
        let delta_t = t2 - t1;
        // 第一条弹幕右边到屏幕右边的距离
        let delta_x = v1 * delta_t - l1;
        if delta_x < gap {
            if l2 <= l1 {
                Collision::Collide {
                    time_needed: (gap - delta_x) / v1,
                }
            } else {
                Collision::Collide {
                    time_needed: (t_total - (w - gap) / v2) - delta_t,
                }
            }
        } else if l2 <= l1 {
            Collision::Separate
        } else {
            // 第一条消失时第二条的头部位置
            let pos = v2 * (t_total - delta_t);
            if pos < (w - gap) {
                Collision::NotEnoughTime
            } else {
                Collision::Collide {
                    time_needed: (pos - (w - gap)) / v2,
                }
            }
        }
    }
}

struct Drawable {
    danmu: Danmu,
    duration: f64,
    style_name: &'static str,
    effect: DrawEffect,
}

enum DrawEffect {
    Move { start: (i32, i32), end: (i32, i32) },
}

impl Drawable {
    fn new(danmu: Danmu, duration: f64, style_name: &'static str, effect: DrawEffect) -> Self {
        Drawable {
            danmu,
            duration,
            style_name,
            effect,
        }
    }
}

struct Canvas {
    float_lanes: Vec<Option<Lane>>,
}

impl Canvas {
    fn new() -> Self {
        let float_lane_count = (FLOAT_PERCENTAGE * HEIGHT as f64 / LANE_SIZE as f64) as usize;
        Canvas {
            float_lanes: vec![None; float_lane_count],
        }
    }

    /// Place one comment. Top, bottom and reverse comments are drawn as
    /// rolling comments too (danmu2ass behaviour — it avoids the occlusion
    /// a fixed row would cause).
    fn draw(&mut self, mut danmu: Danmu) -> Option<Drawable> {
        danmu.timeline_s += TIME_OFFSET;
        if danmu.timeline_s < 0.0 {
            return None;
        }
        danmu.kind = DanmuType::Float;
        self.draw_float(danmu)
    }

    fn draw_float(&mut self, mut danmu: Danmu) -> Option<Drawable> {
        let mut collisions: Vec<(f64, usize)> = Vec::new();
        for idx in 0..self.float_lanes.len() {
            match &self.float_lanes[idx] {
                None => return Some(self.draw_float_in_lane(danmu, idx)),
                Some(lane) => match lane.available_for(&danmu) {
                    Collision::Separate | Collision::NotEnoughTime => {
                        return Some(self.draw_float_in_lane(danmu, idx));
                    }
                    Collision::Collide { time_needed } => {
                        collisions.push((time_needed, idx));
                    }
                },
            }
        }
        // 允许部分弹幕在延迟后填充（最多 1 秒）
        if let Some(&(time_needed, lane_idx)) = collisions.iter().min_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(Ordering::Equal)
                .then(a.1.cmp(&b.1))
        }) && time_needed < 1.0
        {
            danmu.timeline_s += time_needed + 0.01;
            return Some(self.draw_float_in_lane(danmu, lane_idx));
        }
        None
    }

    fn draw_float_in_lane(&mut self, danmu: Danmu, lane_idx: usize) -> Drawable {
        self.float_lanes[lane_idx] = Some(Lane::draw(&danmu));
        let y = lane_idx as i32 * LANE_SIZE as i32;
        let len = danmu.length();
        Drawable::new(
            danmu,
            DURATION,
            "Float",
            DrawEffect::Move {
                start: (WIDTH as i32, y),
                end: (-(len as i32), y),
            },
        )
    }
}

fn ass_styles() -> String {
    let mut out = String::new();
    for name in ["Float", "Bottom", "Top"] {
        let _ = writeln!(
            out,
            "Style: {name},{FONT},{FONT_SIZE},&H{alpha:02x}FFFFFF,&H00FFFFFF,&H{alpha:02x}000000,&H00000000,{BOLD}, 0, 0, 0, 100, 100, 0.00, 0.00, 1, {OUTLINE}, 0, 7, 0, 0, 0, 1",
            alpha = ALPHA,
        );
    }
    out
}

fn ass_header(title: &str) -> String {
    let title = title.replace(['\r', '\n'], " ");
    format!(
        "[Script Info]\n\
        ; Script generated by danmu2ass\n\
        Title: {title}\n\
        Script Updated By: danmu2ass (https://github.com/gwy15/danmu2ass)\n\
        ScriptType: v4.00+\n\
        PlayResX: {WIDTH}\n\
        PlayResY: {HEIGHT}\n\
        Aspect Ratio: {WIDTH}:{HEIGHT}\n\
        Collisions: Normal\n\
        WrapStyle: 2\n\
        ScaledBorderAndShadow: yes\n\
        YCbCr Matrix: TV.601\n\
        \n\
        \n\
        [V4+ Styles]\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
        {styles}\n\
        [Events]\n\
        Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        styles = ass_styles(),
    )
}

/// ASS timestamp `H:MM:SS.cc`, rounded to centiseconds before the split so
/// 59.999 reads `0:01:00.00` instead of a noncanonical `0:00:60.00`.
fn time_point(t: f64) -> String {
    let total_cs = (t.max(0.0) * 100.0).round() as u64;
    let cs = total_cs % 100;
    let secs = total_cs / 100;
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = secs / 3600;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

fn write_dialogue(out: &mut String, drawable: &Drawable) {
    let DrawEffect::Move { start, end } = drawable.effect;
    let (x0, y0) = start;
    let (x1, y1) = end;
    let (r, g, b) = drawable.danmu.rgb;
    let _ = writeln!(
        out,
        "Dialogue: 2,{start},{end},{style},,0,0,0,,{{\\move({x0}, {y0}, {x1}, {y1})\\c&H{b:02x}{g:02x}{r:02x}&}}{text}",
        start = time_point(drawable.danmu.timeline_s),
        end = time_point(drawable.danmu.timeline_s + drawable.duration),
        style = drawable.style_name,
        text = drawable.danmu.content,
    );
}

/// Parse the `<d p="...">text</d>` entries of a Bilibili danmaku XML.
///
/// Entries whose `p` attribute cannot be parsed, or whose mode is one the
/// converter does not draw (advanced 7 / code 8 / BAS 9), are skipped
/// instead of failing the whole file.
fn parse_danmaku(xml: &[u8]) -> Result<Vec<Danmu>, String> {
    use quick_xml::events::Event;

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut current: Option<Danmu> = None;
    let mut content = String::new();
    let mut saw_root = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) if e.name().as_ref() == "d" => {
                let mut p_attr: Option<String> = None;
                for attr in e.attributes() {
                    let attr = attr.map_err(|err| format!("弹幕 XML 属性解析失败: {err}"))?;
                    if attr.key.as_ref() == "p" {
                        p_attr = Some(
                            attr.normalized_value(quick_xml::XmlVersion::Explicit1_0)
                                .map_err(|err| format!("弹幕 p 属性解码失败: {err}"))?
                                .into_owned(),
                        );
                    }
                }
                content.clear();
                current = p_attr.and_then(|p| Danmu::from_xml_p_attr(&p).ok());
            }
            Ok(Event::Text(t)) => {
                if current.is_some() {
                    content.push_str(&t);
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if current.is_some() {
                    if let Some(ch) = e
                        .resolve_char_ref()
                        .map_err(|err| format!("弹幕 XML 字符引用解析失败: {err}"))?
                    {
                        content.push(ch);
                    } else {
                        match &*e {
                            "amp" => content.push('&'),
                            "lt" => content.push('<'),
                            "gt" => content.push('>'),
                            "quot" => content.push('"'),
                            "apos" => content.push('\''),
                            other => {
                                content.push('&');
                                content.push_str(other);
                                content.push(';');
                            }
                        }
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == "d" => {
                if let Some(mut danmu) = current.take() {
                    danmu.content = sanitize_ass_text(&content);
                    out.push(danmu);
                }
                content.clear();
            }
            Ok(Event::Start(e)) => {
                if e.name().as_ref() == "i" {
                    saw_root = true;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => return Err(format!("弹幕 XML 解析失败: {err}")),
        }
        buf.clear();
    }
    if current.is_some() {
        return Err("弹幕 XML 在 <d> 内截断".to_string());
    }
    if !saw_root {
        return Err("弹幕 XML 缺少 <i> 根元素".to_string());
    }
    Ok(out)
}

/// Convert Bilibili danmaku XML into an ASS script.
///
/// Returns the ASS document and the number of events written; a document
/// with no drawable comments is still a valid header-only ASS file.
pub fn xml_to_ass(xml: &[u8], title: &str) -> Result<(String, usize), String> {
    let mut out = ass_header(title);
    let mut canvas = Canvas::new();
    let mut count = 0usize;
    for danmu in parse_danmaku(xml)? {
        if let Some(drawable) = canvas.draw(danmu) {
            write_dialogue(&mut out, &drawable);
            count += 1;
        }
    }
    Ok((out, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?><i>
      <chatserver>chat.bilibili.com</chatserver>
      <d p="1.5,1,25,16777215,1700000000000,0,12345,0">hello &amp; world</d>
      <d p="2.0,5,25,16711680,1700000000001,0,12345,0">顶部弹幕</d>
      <d p="3.0,4,25,255,1700000000002,0,12345,0">底部{bad}</d>
      <d p="4.0,7,25,255,1700000000003,0,12345,0">高级弹幕</d>
      <d p="NaN,1,25,1,0,0,0,0">非有限时间</d>
      <d p="oops">坏弹幕</d>
    </i>"#;

    #[test]
    fn parses_the_p_attr_fields() {
        let danmu =
            Danmu::from_xml_p_attr("0.583,1,25,14893055,1647777083474,0,215087720,0").unwrap();
        assert_eq!(danmu.timeline_s, 0.583);
        assert_eq!(danmu.kind, DanmuType::Float);
        assert_eq!(danmu.rgb, (0xe3, 0x3f, 0xff));
        assert!(Danmu::from_xml_p_attr("0.5,99,25,1,0,0,0,0").is_err());
        assert!(Danmu::from_xml_p_attr("abc,1,25,1,0,0,0,0").is_err());
    }

    #[test]
    fn sanitizes_ass_text() {
        assert_eq!(sanitize_ass_text("a\nb\tc"), "a b c");
        assert_eq!(sanitize_ass_text("{x}"), "\\{x\\}");
    }

    #[test]
    fn converts_known_comments_and_skips_unusable_ones() {
        let (ass, count) = xml_to_ass(SAMPLE.as_bytes(), "示例标题").unwrap();
        assert_eq!(
            count, 3,
            "the advanced-mode and unparsable entries are skipped"
        );
        assert!(ass.contains("ScriptType: v4.00+"));
        assert!(ass.contains("Title: 示例标题"));
        // First comment: 13 ASCII chars -> 25 * 26 / 3 = 216 px * 1.2 = 259.2 -> 259.
        assert!(
            ass.contains(
                "Dialogue: 2,0:00:01.50,0:00:16.50,Float,,0,0,0,,{\\move(1280, 0, -259, 0)\\c&Hffffff&}hello & world"
            ),
            "unexpected first dialogue in:\n{ass}"
        );
        // The top comment is drawn as a rolling one on the next lane.
        assert!(
            ass.contains(
                "Dialogue: 2,0:00:02.00,0:00:17.00,Float,,0,0,0,,{\\move(1280, 32, -120, 32)\\c&H0000ff&}顶部弹幕"
            ),
            "unexpected second dialogue in:\n{ass}"
        );
        // The bottom comment takes the next free lane (lane 2, y = 64).
        assert!(
            ass.contains("Dialogue: 2,0:00:03.00,0:00:18.00,Float,,0,0,0,,{\\move(1280, 64, -199, 64)\\c&Hff0000&}底部\\{bad\\}"),
            "unexpected third dialogue in:\n{ass}"
        );
        assert!(!ass.contains("高级弹幕"));
        assert!(!ass.contains("坏弹幕"));
        assert!(!ass.contains("非有限时间"));
    }

    #[test]
    fn fills_every_lane_then_delays_the_next_comment() {
        let mut xml = String::from(r#"<?xml version="1.0"?><i>"#);
        for _ in 0..12 {
            xml.push_str(r#"<d p="1.0,1,25,16777215,0,0,0,0">a</d>"#);
        }
        xml.push_str("</i>");
        let (ass, count) = xml_to_ass(xml.as_bytes(), "t").unwrap();
        assert_eq!(count, 12);
        // Lanes 0..=10 fill at t=1.0; the 12th waits ~0.46 s and lands on lane 0.
        assert!(
            ass.contains("Dialogue: 2,0:00:01.46,0:00:16.46,Float,,0,0,0,,{\\move(1280, 0, -19, 0)\\c&Hffffff&}a"),
            "unexpected 12th dialogue in:\n{ass}"
        );
    }

    #[test]
    fn timestamps_round_to_centiseconds_before_splitting() {
        assert_eq!(time_point(0.0), "0:00:00.00");
        assert_eq!(time_point(1.5), "0:00:01.50");
        assert_eq!(time_point(59.999), "0:01:00.00");
        assert_eq!(time_point(3599.999), "1:00:00.00");
    }

    #[test]
    fn malformed_or_truncated_xml_is_an_error() {
        assert!(xml_to_ass(b"<i><d p=\"1,1,25,1,0,0,0,0\">x", "t").is_err());
        assert!(xml_to_ass(b"<html></html>", "t").is_err());
    }

    #[test]
    fn empty_or_danmaku_free_xml_still_produces_a_header() {
        let (ass, count) = xml_to_ass(b"<i></i>", "t").unwrap();
        assert_eq!(count, 0);
        assert!(ass.contains("[Events]"));
        assert!(!ass.contains("Dialogue:"));
    }
}
