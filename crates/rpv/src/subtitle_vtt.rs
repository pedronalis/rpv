//! WebVTT text and cue placement projected into the shared subtitle rasterizer.
use rpv_webvtt::{Align, Cue, CueNode};
pub const HEADER: &str = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\nWrapStyle: 1\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV\nStyle: Default,Arial,48,&H00FFFFFF,&H00000000,&H80000000,1,2,1,2,0,0,0\n[Events]\n";
pub struct Projection {
    pub text: String,
    pub spans: Vec<rpv_ass::Span>,
    pub margins: [i32; 2],
}
pub fn project(cue: &Cue, regions: &[rpv_webvtt::Region]) -> Projection {
    let (prefix, margins) = placement(cue, regions);
    let mut text = prefix.clone();
    append(&cue.text, &mut text);
    let mut spans = rpv_ass::parse_text(&prefix);
    typed(&cue.text, [false; 3], &mut spans);
    Projection {
        text,
        spans,
        margins,
    }
}
fn placement(cue: &Cue, regions: &[rpv_webvtt::Region]) -> (String, [i32; 2]) {
    use rpv_webvtt::{LineAlign, PositionAlign, Vertical};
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
            [left.round() as i32, (1920.0 - left - width).round() as i32],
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
        )
    } else {
        (
            format!("{{\\an{}\\pos({:.2},{:.2})}}", align + row, along, line),
            [left.round() as i32, (1920.0 - left - width).round() as i32],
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
            CueNode::Italic(children) => (Some("i"), children),
            CueNode::Bold(children) => (Some("b"), children),
            CueNode::Underline(children) => (Some("u"), children),
            CueNode::Ruby(children)
            | CueNode::RubyText(children)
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

fn typed(nodes: &[CueNode], state: [bool; 3], out: &mut Vec<rpv_ass::Span>) {
    use rpv_ass::{LineBreak, Span, Tag};
    for node in nodes {
        let (property, children) = match node {
            CueNode::Text(text) => {
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        out.push(Span::Break(LineBreak::Hard));
                    }
                    if !line.is_empty() {
                        out.push(Span::Text(line.to_owned()));
                    }
                }
                continue;
            }
            CueNode::Timestamp(_) => continue,
            CueNode::Italic(c) => (Some(0), c),
            CueNode::Bold(c) => (Some(1), c),
            CueNode::Underline(c) => (Some(2), c),
            CueNode::Ruby(c)
            | CueNode::RubyText(c)
            | CueNode::Class { children: c, .. }
            | CueNode::Voice { children: c, .. }
            | CueNode::Lang { children: c, .. } => (None, c),
        };
        let mut child = state;
        let tag = |index: usize, value: bool| match index {
            0 => Tag::Italic(Some(value)),
            1 => Tag::Bold(Some(i32::from(value))),
            _ => Tag::Underline(Some(value)),
        };
        if let Some(index) = property {
            child[index] = true;
            out.push(Span::Tags(vec![tag(index, true)]));
        }
        typed(children, child, out);
        if let Some(index) = property {
            out.push(Span::Tags(vec![tag(index, state[index])]));
        }
    }
}
