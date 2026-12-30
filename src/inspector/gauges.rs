//! The figures of the Status tab, drawn one way everywhere: tiles, meters and the token breakdown.

use super::format::format_commas;
use crate::{paint, Theme};
use fltk::{
    draw,
    enums::{Align, Color, Font},
};

const BAR_H: i32 = 8;
const GAP: i32 = 8;

/// A column with a small caption and one figure.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Tile {
    pub caption: &'static str,
    pub value: String,
    /// Theme color of the figure.
    pub color: &'static str,
    /// How much of its cap is used, 0 to 1.
    pub filled: Option<f64>,
}

/// A caption, a figure at the right, and a bar below them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Meter {
    pub caption: String,
    pub value: String,
    /// `None` when the agent does not say.
    pub filled: Option<f64>,
    /// Where something happens by itself, 0 to 1.
    pub mark: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    fn rows(&self) -> [(&'static str, u64, &'static str); 4] {
        [
            ("Input", self.input, "accent"),
            ("Output", self.output, "good"),
            ("Cache read", self.cache_read, "dim"),
            ("Cache write", self.cache_write, "exec"),
        ]
    }
}

/// The meters of an agent's limits, from a summary such as `five_hour: 42% · seven_day: 15%`.
/// There is always one, so that the card keeps its shape.
pub(super) fn limit_meters(summary: &str) -> Vec<Meter> {
    let mut meters: Vec<Meter> = summary
        .split(" · ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.rsplit_once(": ").unwrap_or(("", part));
            let percent = value.strip_suffix('%').and_then(|n| n.parse::<f64>().ok());
            Meter {
                caption: limit_name(name),
                value: value.into(),
                filled: percent.map(|p| p / 100.0),
                mark: None,
            }
        })
        .collect();
    if meters.is_empty() {
        meters.push(Meter {
            caption: limit_name(""),
            value: "Not reported".into(),
            ..Default::default()
        });
    }
    meters
}

fn limit_name(raw: &str) -> String {
    let raw = raw.trim();
    for (key, name) in [("five_hour", "5-hour limit"), ("seven_day", "7-day limit")] {
        if let Some(rest) = raw.strip_prefix(key) {
            let rest = rest.trim_start_matches('_').replace('_', " ");
            return if rest.is_empty() {
                name.into()
            } else {
                format!("{name} ({rest})")
            };
        }
    }
    match raw {
        "" => "Limits".into(),
        _ => format!("{} limit", raw.replace('_', " ")),
    }
}

fn caption_h(t: &Theme) -> i32 {
    paint::hint_size(t) + 5
}

pub(super) fn tiles_height(t: &Theme) -> i32 {
    paint::hint_size(t) + paint::control_size(t) + 16
}

pub(super) fn meters_height(count: usize, t: &Theme) -> i32 {
    count as i32 * (caption_h(t) + 3 + BAR_H + GAP) - GAP
}

pub(super) fn tokens_height(t: &Theme) -> i32 {
    BAR_H + 4 + 5 * caption_h(t)
}

fn bar(x: i32, y: i32, w: i32, h: i32, filled: f64, fill: Color, t: &Theme) {
    let track = t.color("section");
    paint::surface(x, y, w, h, track, t.color("outline"), h / 2);
    if filled > 0.0 {
        let fw = ((w as f64 * filled.min(1.0)).round() as i32).clamp(h.min(w), w);
        paint::surface(x, y, fw, h, fill, fill, h / 2);
    }
}

/// Fills the frame with tiles of one width.
pub(super) fn draw_tiles((x, y, w, h): (i32, i32, i32, i32), tiles: &[Tile], t: &Theme) {
    draw::draw_rect_fill(x, y, w, h, t.color("bg"));
    let n = tiles.len().max(1) as i32;
    let tw = (w - GAP * (n - 1)) / n;
    let (small, size) = (paint::hint_size(t), paint::control_size(t));
    for (i, tile) in (0..).zip(tiles) {
        let ix = x + i * (tw + GAP);
        // The last one takes what rounding left.
        let iw = if i == n - 1 { x + w - ix } else { tw };
        draw::set_font(Font::Helvetica, small);
        let caption = paint::truncate(tile.caption, iw);
        paint::label(
            &caption,
            ix,
            y + 1,
            iw,
            small + 4,
            t.color("dim"),
            Align::Left,
        );
        draw::set_font(Font::HelveticaBold, size);
        let value = paint::truncate(&tile.value, iw);
        let color = t.color(tile.color);
        paint::label(&value, ix, y + small + 5, iw, size + 5, color, Align::Left);
        if let Some(filled) = tile.filled {
            let fill = if tile.color == "text" {
                t.color("accent")
            } else {
                color
            };
            draw::draw_rect_fill(ix, y + h - 4, iw, 3, t.color("section"));
            let fw = (iw as f64 * filled.clamp(0.0, 1.0)).round() as i32;
            draw::draw_rect_fill(ix, y + h - 4, fw, 3, fill);
        }
    }
}

pub(super) fn draw_meters((x, y, w, h): (i32, i32, i32, i32), meters: &[Meter], t: &Theme) {
    draw::draw_rect_fill(x, y, w, h, t.color("bg"));
    let line = caption_h(t);
    let mut y = y;
    for m in meters {
        draw::set_font(Font::Helvetica, paint::hint_size(t));
        let value_w = (draw::measure(&m.value, false).0 + 6).min(w * 2 / 3);
        let caption_w = w - value_w - 4;
        let caption = paint::truncate(&m.caption, caption_w);
        paint::label(&caption, x, y, caption_w, line, t.color("dim"), Align::Left);
        paint::label(
            &paint::truncate(&m.value, value_w),
            x + w - value_w,
            y,
            value_w,
            line,
            t.color(if m.filled.is_some() { "text" } else { "faint" }),
            Align::Right,
        );
        let bar_y = y + line + 3;
        // Reserve the same row for an unknown reading, without implying zero use.
        y = bar_y + BAR_H + GAP;
        let Some(filled) = m.filled else {
            continue;
        };
        let color = match filled {
            f if f >= 0.9 => "bad",
            f if f >= 0.7 => "exec",
            _ => "accent",
        };
        bar(x, bar_y, w, BAR_H, filled, t.color(color), t);
        if let Some(mark) = m.mark {
            let mx = x + (w as f64 * mark.clamp(0.05, 0.98)).round() as i32;
            draw::set_draw_color(t.color("dim"));
            draw::draw_line(mx, bar_y - 1, mx, bar_y + BAR_H);
        }
    }
}

/// What the tokens were, as a stacked bar with a line for each kind, and how long the last turn took.
pub(super) fn draw_tokens(
    (x, y, w, h): (i32, i32, i32, i32),
    tokens: Tokens,
    last_turn: &str,
    t: &Theme,
) {
    draw::draw_rect_fill(x, y, w, h, t.color("bg"));
    bar(x, y, w, BAR_H, 0.0, t.color("accent"), t);
    let rows = tokens.rows();
    let total: f64 = rows.iter().map(|r| r.1 as f64).sum();
    let (mut bx, end) = (x + 1, x + w - 1);
    for (_, n, color) in rows.iter().filter(|r| r.1 > 0) {
        let share = ((w - 2) as f64 * *n as f64 / total).round() as i32;
        let share = share.max(2).min(end - bx);
        if share > 0 {
            draw::draw_rect_fill(bx, y + 1, share, BAR_H - 2, t.color(color));
        }
        bx += share;
    }
    draw::set_font(Font::Helvetica, paint::hint_size(t));
    let line = caption_h(t);
    let mut ly = y + BAR_H + 4;
    let mut row = |caption: &str, value: &str, dot: Option<&str>| {
        if let Some(dot) = dot {
            draw::draw_circle_fill(x + 1, ly + line / 2 - 3, 6, t.color(dot));
        }
        paint::label(
            caption,
            x + 11,
            ly,
            w / 2,
            line,
            t.color("dim"),
            Align::Left,
        );
        paint::label(
            value,
            x + w / 2,
            ly,
            w - w / 2,
            line,
            t.color("text"),
            Align::Right,
        );
        ly += line;
    };
    for (caption, n, color) in rows {
        row(caption, &format_commas(n), Some(color));
    }
    row("Last turn", last_turn, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_limit_gets_a_meter() {
        let got = limit_meters("five_hour: 42% · seven_day_opus: 100% · daily: rejected");
        let got: Vec<_> = got
            .iter()
            .map(|m| (m.caption.as_str(), m.value.as_str(), m.filled))
            .collect();
        assert_eq!(
            got,
            [
                ("5-hour limit", "42%", Some(0.42)),
                ("7-day limit (opus)", "100%", Some(1.0)),
                ("daily limit", "rejected", None),
            ]
        );
    }

    #[test]
    fn a_reported_zero_is_distinct_from_an_unknown_limit() {
        let meters = limit_meters("five_hour: 0% · seven_day: unavailable");
        assert_eq!(meters[0].filled, Some(0.0));
        assert_eq!(meters[1].filled, None);
    }

    #[test]
    fn an_agent_without_limits_keeps_the_row() {
        let got = limit_meters("  ");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].caption, "Limits");
        assert_eq!(got[0].value, "Not reported");
        assert_eq!(got[0].filled, None);
    }
}
