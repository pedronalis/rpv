//! WebVTT cue text tokenizer and tree builder.

/// One node of the cue text tree from the specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CueNode {
    Text(String),
    /// An inline cue timestamp, in milliseconds.
    Timestamp(u64),
    Class {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Italic {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Bold {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Underline {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Ruby {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    RubyText {
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Voice {
        name: String,
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
    Lang {
        language: String,
        classes: Vec<String>,
        children: Vec<CueNode>,
    },
}

impl CueNode {
    /// All text below this node, including ruby annotations.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.append_text(&mut out, true);
        out
    }

    /// All text below this node, excluding ruby annotations.
    pub fn chapter_text(&self) -> String {
        let mut out = String::new();
        self.append_text(&mut out, false);
        out
    }

    pub(crate) fn append_text(&self, out: &mut String, ruby_text: bool) {
        match self {
            CueNode::Text(text) => out.push_str(text),
            CueNode::Timestamp(_) => (),
            CueNode::Class { children, .. }
            | CueNode::Italic { children, .. }
            | CueNode::Bold { children, .. }
            | CueNode::Underline { children, .. }
            | CueNode::Ruby { children, .. }
            | CueNode::Voice { children, .. }
            | CueNode::Lang { children, .. } => {
                for child in children {
                    child.append_text(out, ruby_text);
                }
            }
            CueNode::RubyText { children, .. } => {
                if ruby_text {
                    for child in children {
                        child.append_text(out, ruby_text);
                    }
                }
            }
        }
    }
}

/// Deepest element nesting kept; hostile input cannot make the tree (or its drop) overflow a stack.
const MAX_DEPTH: usize = 256;

/// Parses cue text with the WebVTT cue text parsing rules.
pub fn parse_cue_text(text: &str) -> Vec<CueNode> {
    let input: Vec<char> = text.chars().collect();
    let mut position = 0usize;
    let mut root = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    while position < input.len() {
        match next_token(&input, &mut position) {
            Token::Text(text) => {
                if !text.is_empty() {
                    append(&mut root, &mut stack, CueNode::Text(text));
                }
            }
            Token::Timestamp(body) => {
                let body: String = body.iter().collect();
                if let Some(ms) = crate::parse_timestamp(&body) {
                    append(&mut root, &mut stack, CueNode::Timestamp(ms));
                }
            }
            Token::Start {
                name,
                classes,
                annotation,
            } => {
                let kind = match name.as_str() {
                    "c" => Some(Kind::Class(classes)),
                    "i" => Some(Kind::Italic(classes)),
                    "b" => Some(Kind::Bold(classes)),
                    "u" => Some(Kind::Underline(classes)),
                    "ruby" => Some(Kind::Ruby(classes)),
                    "rt" if matches!(stack.last().map(|f| &f.kind), Some(Kind::Ruby(_))) => {
                        Some(Kind::RubyText(classes))
                    }
                    "v" => Some(Kind::Voice {
                        name: annotation,
                        classes,
                    }),
                    "lang" => Some(Kind::Lang {
                        language: annotation,
                        classes,
                    }),
                    _ => None,
                };
                if let Some(kind) = kind
                    && stack.len() < MAX_DEPTH
                {
                    stack.push(Frame {
                        kind,
                        children: Vec::new(),
                    });
                }
            }
            Token::End(name) => {
                let current = stack.last().map(|frame| &frame.kind);
                let closes = matches!(
                    (name.as_str(), current),
                    ("c", Some(Kind::Class(_)))
                        | ("i", Some(Kind::Italic(_)))
                        | ("b", Some(Kind::Bold(_)))
                        | ("u", Some(Kind::Underline(_)))
                        | ("v", Some(Kind::Voice { .. }))
                        | ("lang", Some(Kind::Lang { .. }))
                        | ("ruby", Some(Kind::Ruby(_)))
                        | ("rt", Some(Kind::RubyText(_)))
                );
                if closes {
                    close(&mut root, &mut stack);
                } else if name == "ruby" && matches!(current, Some(Kind::RubyText(_))) {
                    // `</ruby>` inside ruby text closes the annotation and the ruby span.
                    close(&mut root, &mut stack);
                    close(&mut root, &mut stack);
                }
            }
        }
    }
    while !stack.is_empty() {
        close(&mut root, &mut stack);
    }
    root
}

enum Kind {
    Class(Vec<String>),
    Italic(Vec<String>),
    Bold(Vec<String>),
    Underline(Vec<String>),
    Ruby(Vec<String>),
    RubyText(Vec<String>),
    Voice {
        name: String,
        classes: Vec<String>,
    },
    Lang {
        language: String,
        classes: Vec<String>,
    },
}

struct Frame {
    kind: Kind,
    children: Vec<CueNode>,
}

fn append(root: &mut Vec<CueNode>, stack: &mut [Frame], node: CueNode) {
    match stack.last_mut() {
        Some(frame) => frame.children.push(node),
        None => root.push(node),
    }
}

fn close(root: &mut Vec<CueNode>, stack: &mut Vec<Frame>) {
    let Some(frame) = stack.pop() else {
        return;
    };
    let node = match frame.kind {
        Kind::Class(classes) => CueNode::Class {
            classes,
            children: frame.children,
        },
        Kind::Italic(classes) => CueNode::Italic {
            classes,
            children: frame.children,
        },
        Kind::Bold(classes) => CueNode::Bold {
            classes,
            children: frame.children,
        },
        Kind::Underline(classes) => CueNode::Underline {
            classes,
            children: frame.children,
        },
        Kind::Ruby(classes) => CueNode::Ruby {
            classes,
            children: frame.children,
        },
        Kind::RubyText(classes) => CueNode::RubyText {
            classes,
            children: frame.children,
        },
        Kind::Voice { name, classes } => CueNode::Voice {
            name,
            classes,
            children: frame.children,
        },
        Kind::Lang { language, classes } => CueNode::Lang {
            language,
            classes,
            children: frame.children,
        },
    };
    append(root, stack, node);
}

enum Token {
    Text(String),
    Start {
        name: String,
        classes: Vec<String>,
        annotation: String,
    },
    End(String),
    Timestamp(Vec<char>),
}

enum State {
    Data,
    Tag,
    StartTag,
    Class,
    Annotation,
    AnnotationReference,
    EndTag,
    TimestampTag,
}

/// Returns one token and advances `position`. Every call that starts before the end consumes at
/// least one character (a text token may stop before `<`, and the next call reads the tag).
fn next_token(input: &[char], position: &mut usize) -> Token {
    let mut state = State::Data;
    let mut result = String::new();
    let mut classes: Vec<String> = Vec::new();
    let mut buffer = String::new();
    loop {
        let c = input.get(*position).copied();
        state = match state {
            State::Data => match c {
                Some('&') => {
                    *position += 1;
                    let (text, end) = reference(input, *position - 1, false)
                        .unwrap_or_else(|| ("&".to_string(), *position));
                    result.push_str(&text);
                    *position = end;
                    State::Data
                }
                Some('<') if result.is_empty() => {
                    *position += 1;
                    State::Tag
                }
                Some('<') => return Token::Text(result),
                Some(character) => {
                    result.push(character);
                    *position += 1;
                    State::Data
                }
                None => return Token::Text(result),
            },
            State::Tag => match c {
                Some(' ' | '\t' | '\n' | '\x0c') => {
                    *position += 1;
                    State::Annotation
                }
                Some('.') => {
                    *position += 1;
                    State::Class
                }
                Some('/') => {
                    *position += 1;
                    State::EndTag
                }
                Some(character) if character.is_ascii_digit() => {
                    result.clear();
                    result.push(character);
                    *position += 1;
                    State::TimestampTag
                }
                Some('>') => {
                    *position += 1;
                    return Token::Start {
                        name: String::new(),
                        classes: Vec::new(),
                        annotation: String::new(),
                    };
                }
                None => {
                    return Token::Start {
                        name: String::new(),
                        classes: Vec::new(),
                        annotation: String::new(),
                    };
                }
                Some(character) => {
                    result.clear();
                    result.push(character);
                    *position += 1;
                    State::StartTag
                }
            },
            State::StartTag => match c {
                Some(' ' | '\t' | '\x0c') => {
                    *position += 1;
                    State::Annotation
                }
                Some('\n') => {
                    buffer.push('\n');
                    *position += 1;
                    State::Annotation
                }
                Some('.') => {
                    *position += 1;
                    State::Class
                }
                Some('>') => {
                    *position += 1;
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: String::new(),
                    };
                }
                None => {
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: String::new(),
                    };
                }
                Some(character) => {
                    result.push(character);
                    *position += 1;
                    State::StartTag
                }
            },
            State::Class => match c {
                Some(' ' | '\t' | '\x0c') => {
                    classes.push(std::mem::take(&mut buffer));
                    *position += 1;
                    State::Annotation
                }
                Some('\n') => {
                    classes.push(std::mem::take(&mut buffer));
                    buffer.push('\n');
                    *position += 1;
                    State::Annotation
                }
                Some('.') => {
                    classes.push(std::mem::take(&mut buffer));
                    *position += 1;
                    State::Class
                }
                Some('>') => {
                    classes.push(std::mem::take(&mut buffer));
                    *position += 1;
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: String::new(),
                    };
                }
                None => {
                    classes.push(std::mem::take(&mut buffer));
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: String::new(),
                    };
                }
                Some(character) => {
                    buffer.push(character);
                    *position += 1;
                    State::Class
                }
            },
            State::Annotation => match c {
                Some('&') => {
                    *position += 1;
                    State::AnnotationReference
                }
                Some('>') => {
                    *position += 1;
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: normalize(&buffer),
                    };
                }
                None => {
                    return Token::Start {
                        name: result,
                        classes,
                        annotation: normalize(&buffer),
                    };
                }
                Some(character) => {
                    buffer.push(character);
                    *position += 1;
                    State::Annotation
                }
            },
            State::AnnotationReference => {
                if let Some((text, end)) = reference(input, *position - 1, true) {
                    buffer.push_str(&text);
                    *position = end;
                } else {
                    buffer.push('&');
                }
                State::Annotation
            }
            State::EndTag => match c {
                Some('>') => {
                    *position += 1;
                    return Token::End(result);
                }
                None => return Token::End(result),
                Some(character) => {
                    result.push(character);
                    *position += 1;
                    State::EndTag
                }
            },
            State::TimestampTag => match c {
                Some('>') => {
                    *position += 1;
                    return Token::Timestamp(result.chars().collect());
                }
                None => return Token::Timestamp(result.chars().collect()),
                Some(character) => {
                    result.push(character);
                    *position += 1;
                    State::TimestampTag
                }
            },
        };
    }
}

fn normalize(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// Consumes an HTML character reference starting at `amp` (the `&`). Returns the decoded text and
/// the position after it, or `None` when the text stays literal.
fn reference(input: &[char], amp: usize, annotation: bool) -> Option<(String, usize)> {
    let mut at = amp + 1;
    if at >= input.len() {
        return None;
    }
    if annotation && input[at] == '>' {
        return None;
    }
    if input[at] == '#' {
        at += 1;
        let hex = matches!(input.get(at), Some('x' | 'X'));
        if hex {
            at += 1;
        }
        let start = at;
        while let Some(&c) = input.get(at) {
            if (hex && c.is_ascii_hexdigit()) || (!hex && c.is_ascii_digit()) {
                at += 1;
            } else {
                break;
            }
        }
        if at == start {
            return None;
        }
        let digits: String = input[start..at].iter().collect();
        let value = u32::from_str_radix(&digits, if hex { 16 } else { 10 }).ok()?;
        if input.get(at) == Some(&';') {
            at += 1;
        }
        return Some((numeric(value).to_string(), at));
    }
    let start = at;
    while let Some(&c) = input.get(at) {
        if c.is_ascii_alphanumeric() {
            at += 1;
        } else {
            break;
        }
    }
    if at == start {
        return None;
    }
    if input.get(at) != Some(&';') {
        return None;
    }
    let run: String = input[start..at].iter().collect();
    let decoded = match run.as_str() {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "nbsp" => '\u{a0}',
        "lrm" => '\u{200e}',
        "rlm" => '\u{200f}',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "mdash" => '\u{2014}',
        "ndash" => '\u{2013}',
        _ => return None,
    };
    Some((decoded.to_string(), at + 1))
}

/// HTML numeric character reference mapping for the C1 range.
fn numeric(value: u32) -> char {
    match value {
        0 | 0xd800..=0xdfff | 0x110000.. => '\u{fffd}',
        0x80 => '\u{20ac}',
        0x82 => '\u{201a}',
        0x83 => '\u{192}',
        0x84 => '\u{201e}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{2c6}',
        0x89 => '\u{2030}',
        0x8a => '\u{160}',
        0x8b => '\u{2039}',
        0x8c => '\u{152}',
        0x8e => '\u{17d}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201c}',
        0x94 => '\u{201d}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{2dc}',
        0x99 => '\u{2122}',
        0x9a => '\u{161}',
        0x9b => '\u{203a}',
        0x9c => '\u{153}',
        0x9e => '\u{17e}',
        0x9f => '\u{178}',
        _ => char::from_u32(value).unwrap_or('\u{fffd}'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(input: &str) -> String {
        let mut out = String::new();
        for node in parse_cue_text(input) {
            node.append_text(&mut out, true);
        }
        out
    }

    #[test]
    fn tags_build_a_tree_and_unknown_tags_are_dropped() {
        let nodes = parse_cue_text("a<b>bold <i>both</i></b><x>lost</x>");
        assert_eq!(
            nodes,
            [
                CueNode::Text("a".into()),
                CueNode::Bold {
                    classes: vec![],
                    children: vec![
                        CueNode::Text("bold ".into()),
                        CueNode::Italic {
                            classes: vec![],
                            children: vec![CueNode::Text("both".into())]
                        },
                    ]
                },
                CueNode::Text("lost".into()),
            ]
        );
    }

    #[test]
    fn classes_voice_lang_ruby_and_rt_are_typed() {
        let nodes = parse_cue_text(
            "<c.red.big>x</c><v.loud Roger>hi</v><lang ja><ruby>愛<rt>あい</rt></ruby></lang>",
        );
        assert!(matches!(
            &nodes[0],
            CueNode::Class { classes, .. } if classes == &["red", "big"]
        ));
        assert!(matches!(
            &nodes[1],
            CueNode::Voice { name, classes, .. } if name == "Roger" && classes == &["loud"]
        ));
        assert!(matches!(
            &nodes[2],
            CueNode::Lang { language, children, .. }
                if language == "ja" && matches!(&children[0], CueNode::Ruby { .. })
        ));
        assert_eq!(text("愛<rt>あい</rt>"), "愛あい");
    }

    #[test]
    fn entities_and_numeric_references_decode() {
        assert_eq!(
            text("&amp;&lt;&gt;&nbsp;&lrm;&rlm;&quot;&apos;&mdash;&ndash;&#233;&#x1F600;"),
            "&<>\u{a0}\u{200e}\u{200f}\"'—–é😀"
        );
        assert_eq!(text("&unknown; &ampx &amp"), "&unknown; &ampx &amp");
        assert_eq!(text("&#0;"), "\u{fffd}");
    }

    #[test]
    fn internal_timestamps_are_kept_and_bad_ones_dropped() {
        let nodes = parse_cue_text("a<00:01.000>b<00:99.000>c<1:2.000>");
        assert!(matches!(nodes[1], CueNode::Timestamp(1000)));
        let mut out = String::new();
        for node in &nodes {
            node.append_text(&mut out, true);
        }
        assert_eq!(out, "abc");
    }

    #[test]
    fn unclosed_and_mismatched_tags_never_escape() {
        assert_eq!(text("<b>one<i>two"), "onetwo");
        assert_eq!(text("</b></i>x"), "x");
        assert_eq!(text("<c>"), "");
        assert_eq!(text("<v &>Roger &amp; co"), "Roger & co");
    }
}
