//! WebVTT text and cue placement projected into the shared subtitle rasterizer.
use rpv_webvtt::{Align, Cue, CueNode};
mod color;
mod font;
mod palette;
mod ruby;
mod size;
pub(crate) use color::Sheet;
pub(crate) use ruby::RubyFrames;
pub use ruby::RubyLayout;
pub(crate) use size::Sizing;
pub const HEADER: &str = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\nWrapStyle: 1\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV\nStyle: Default,Arial,48,&H00FFFFFF,&H00000000,&H80000000,1,2,1,2,0,0,0\n[Events]\n";
pub struct Projection {
    pub text: String,
    pub spans: Vec<rpv_ass::Span>,
    pub margins: [i32; 2],
    pub margin_v: i32,
    pub(crate) base_spans: Vec<rpv_ass::Span>,
    pub(crate) ruby: Vec<color::Ruby>,
    pub(crate) sizing: Sizing,
    pub(crate) base_sizing: Sizing,
    pub(crate) visibility: Vec<color::visibility::PaintSpan>,
    pub(crate) base_visibility: Vec<color::visibility::PaintSpan>,
}
pub fn project(cue: &Cue, regions: &[rpv_webvtt::Region]) -> Projection {
    project_with_sheet(cue, regions, &Sheet::new(&[]))
}
pub(crate) fn project_with_sheet(
    cue: &Cue,
    regions: &[rpv_webvtt::Region],
    sheet: &Sheet,
) -> Projection {
    let (prefix, margins, margin_v) = placement(cue, regions);
    let mut text = prefix.clone();
    append(&cue.text, &mut text);
    let mut spans = rpv_ass::parse_text(&prefix);
    let parts = color::parts(cue, sheet);
    let prefix_len = spans.len();
    let mut base_spans = spans.clone();
    spans.extend(parts.all);
    base_spans.extend(parts.base);
    Projection {
        text,
        spans,
        margins,
        margin_v,
        base_spans,
        ruby: parts.ruby,
        sizing: parts.sizing.shifted(prefix_len),
        base_sizing: parts.base_sizing.shifted(prefix_len),
        visibility: parts.visibility,
        base_visibility: parts.base_visibility,
    }
}
fn placement(cue: &Cue, regions: &[rpv_webvtt::Region]) -> (String, [i32; 2], i32) {
    use rpv_webvtt::{LineAlign, PositionAlign, Scroll, Vertical};
    let align = match cue.settings.align {
        Align::Start | Align::Left => 1,
        Align::Center => 2,
        Align::End | Align::Right => 3,
    };
    if let Some(region) = cue
        .settings
        .region
        .as_ref()
        .and_then(|id| regions.iter().find(|r| &r.id == id))
    {
        let width = region.width * 19.2;
        let height = region.lines as f64 * 60.0;
        let left = region.viewport_anchor.0 * 19.2 - region.region_anchor.0 / 100.0 * width;
        let top = region.viewport_anchor.1 * 10.8 - region.region_anchor.1 / 100.0 * height;
        let margins = [
            left.round().max(0.0) as i32,
            (1920.0 - left - width).round().max(0.0) as i32,
        ];
        if region.scroll == Scroll::Up {
            // Omit `\pos` so simultaneous scroll-up cues stack upward inside the clipped region.
            let margin_v = (1080.0 - (top + height)).round().max(0.0) as i32;
            return (
                format!(
                    "{{\\an{}\\clip({:.2},{:.2},{:.2},{:.2})}}",
                    align,
                    left,
                    top,
                    left + width,
                    top + height
                ),
                margins,
                margin_v,
            );
        }
        let x = left + width * (align - 1) as f64 / 2.0;
        return (
            format!(
                "{{\\an{}\\pos({:.2},{:.2})\\clip({:.2},{:.2},{:.2},{:.2})}}",
                align,
                x,
                top + height,
                left,
                top,
                left + width,
                top + height
            ),
            margins,
            0,
        );
    }
    let vertical = cue.settings.vertical;
    let primary = if vertical.is_some() { 1080.0 } else { 1920.0 };
    let cross = if vertical.is_some() { 1920.0 } else { 1080.0 };
    let position = cue.settings.position.map_or(
        match cue.settings.align {
            Align::Left => 0.0,
            Align::Right => 100.0,
            _ => 50.0,
        },
        |p| p.value,
    );
    let anchor = match cue.settings.position.map(|p| p.align).unwrap_or_default() {
        PositionAlign::LineLeft => 0.0,
        PositionAlign::Center => 0.5,
        PositionAlign::LineRight => 1.0,
        PositionAlign::Auto => (align - 1) as f64 / 2.0,
    };
    let maximum = if anchor == 0.0 {
        100.0 - position
    } else if anchor == 1.0 {
        position
    } else {
        2.0 * position.min(100.0 - position)
    };
    let width = cue.settings.size.min(maximum).clamp(0.0, 100.0) * primary / 100.0;
    let left = position * primary / 100.0 - anchor * width;
    let along = left + width * (align - 1) as f64 / 2.0;
    if vertical.is_none() && cue.settings.line.is_none() && cue.settings.position.is_none() {
        // Without explicit line/position, let ASS collision resolution stack overlapping cues.
        return (
            format!("{{\\an{align}}}"),
            [
                left.round().max(0.0) as i32,
                (1920.0 - left - width).round().max(0.0) as i32,
            ],
            54,
        );
    }
    let (line, row) = cue.settings.line.map_or((cross - 54.0, 0), |l| {
        if l.snap_to_lines {
            if l.value < 0.0 {
                (cross + l.value * 60.0, 0)
            } else {
                (l.value * 60.0, 6)
            }
        } else {
            (
                l.value * cross / 100.0,
                match l.align {
                    LineAlign::Start => 6,
                    LineAlign::Center => 3,
                    LineAlign::End => 0,
                },
            )
        }
    });
    if let Some(direction) = vertical {
        let x = if direction == Vertical::Rl && cue.settings.line.is_none_or(|l| l.snap_to_lines) {
            cross - line
        } else {
            line
        };
        // ASS rotates the line's shaped Latin runs; masks are rasterized by the subtitle worker.
        (
            format!(
                "{{\\an{}\\pos({:.2},{:.2})\\org({:.2},{:.2})\\frz270}}",
                align + row,
                x,
                along,
                x,
                along
            ),
            [0, (1920.0 - width).round() as i32],
            0,
        )
    } else {
        (
            format!("{{\\an{}\\pos({:.2},{:.2})}}", align + row, along, line),
            [left.round() as i32, (1920.0 - left - width).round() as i32],
            0,
        )
    }
}
fn append(nodes: &[CueNode], out: &mut String) {
    for node in nodes {
        let (tag, children) = match node {
            CueNode::Text(text) => {
                out.push_str(&text.replace('\n', "\\N").replace('{', "\\{"));
                continue;
            }
            CueNode::Timestamp(_) => continue,
            CueNode::Italic { children, .. } => (Some("i"), children),
            CueNode::Bold { children, .. } => (Some("b"), children),
            CueNode::Underline { children, .. } => (Some("u"), children),
            CueNode::Ruby { children, .. }
            | CueNode::RubyText { children, .. }
            | CueNode::Class { children, .. }
            | CueNode::Voice { children, .. }
            | CueNode::Lang { children, .. } => (None, children),
        };
        if let Some(tag) = tag {
            out.push_str(&format!("{{\\{tag}1}}"));
        }
        append(children, out);
        if let Some(tag) = tag {
            out.push_str(&format!("{{\\{tag}0}}"));
        }
    }
}
