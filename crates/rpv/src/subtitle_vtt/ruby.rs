//! Ruby geometry is prepared and positioned only by the low-priority subtitle worker.
use super::color::Ruby;
use super::color::visibility::{self, PaintSpan};
use super::size::Sizing;
use crate::subtitle::Cue;
use rpv_ass::{Alignment, FontSizeChange, PacketEvent, Span, Tag};
use rpv_assrender::{Clip, LayoutFrame, Rect};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Debug)]
pub struct RubyLayout {
    base: Arc<PacketEvent>,
    annotations: Vec<Ruby>,
    sizing: Sizing,
    visibility: Arc<Vec<PaintSpan>>,
    boundaries: Vec<i64>,
}
impl RubyLayout {
    pub(crate) fn new(
        source: &Arc<PacketEvent>,
        spans: Vec<Span>,
        annotations: Vec<Ruby>,
        sizing: Sizing,
        visibility: Vec<PaintSpan>,
    ) -> Option<Arc<Self>> {
        let annotations: Vec<_> = annotations
            .into_iter()
            .filter(|r| {
                r.end > r.start
                    && r.spans
                        .iter()
                        .any(|s| matches!(s,Span::Text(t) if !t.is_empty()))
            })
            .collect();
        if annotations.is_empty() && sizing.0.is_empty() && visibility.is_empty() {
            return None;
        }
        let mut base = source.as_ref().clone();
        base.event.spans = spans;
        let mut boundaries: Vec<_> = visibility
            .iter()
            .chain(annotations.iter().flat_map(|r| &r.visibility))
            .flat_map(|span| {
                span.values
                    .iter()
                    .skip(1)
                    .filter_map(|(time, _)| i64::try_from(*time).ok())
            })
            .collect();
        for span in &source.event.spans {
            if let Span::Tags(tags) = span {
                for tag in tags {
                    if let Tag::Transform(t) = tag {
                        boundaries.push(source.start_ms.saturating_add(i64::from(t.start_ms)));
                        boundaries.push(source.start_ms.saturating_add(i64::from(t.end_ms)));
                    }
                }
            }
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        Some(Arc::new(Self {
            base: Arc::new(base),
            annotations,
            sizing,
            visibility: Arc::new(visibility),
            boundaries,
        }))
    }

    pub(crate) fn next_boundary(&self, time: i64) -> Option<i64> {
        self.boundaries
            .get(self.boundaries.partition_point(|t| *t <= time))
            .copied()
    }
}
struct Placement {
    base: u32,
    annotation: u32,
    start: usize,
    end: usize,
}
pub(crate) struct RubyFrames {
    ids: HashMap<(u32, usize), u32>,
    next: Option<u32>,
    placements: Vec<Placement>,
    viewport: [u32; 2],
    resized: bool,
    sized: HashMap<usize, (Arc<PacketEvent>, Arc<PacketEvent>)>,
    visibility: HashMap<u32, Arc<Vec<PaintSpan>>>,
}
impl Default for RubyFrames {
    fn default() -> Self {
        Self {
            ids: HashMap::new(),
            next: Some(u32::MAX),
            placements: vec![],
            viewport: [1920, 1080],
            resized: false,
            sized: HashMap::new(),
            visibility: HashMap::new(),
        }
    }
}
// Range-add / range-max over half-open event intervals. Retained history must
// not consume the native renderer's cap of 512 simultaneously visible events.
struct IntervalBudget {
    times: Vec<i64>,
    max: Vec<usize>,
    lazy: Vec<usize>,
}
impl IntervalBudget {
    fn new(events: &[Arc<PacketEvent>]) -> Self {
        let mut times: Vec<_> = events.iter().flat_map(|e| [e.start_ms, e.end_ms]).collect();
        times.sort_unstable();
        times.dedup();
        let nodes = 4 * times.len().max(1);
        let mut budget = Self {
            times,
            max: vec![0; nodes],
            lazy: vec![0; nodes],
        };
        for e in events {
            if let Some((l, r)) = budget.range(e.start_ms, e.end_ms) {
                budget.add(1, 0, budget.times.len() - 1, l, r);
            }
        }
        budget
    }
    fn range(&self, start: i64, end: i64) -> Option<(usize, usize)> {
        if start >= end {
            return None;
        }
        Some((
            self.times.binary_search(&start).ok()?,
            self.times.binary_search(&end).ok()?,
        ))
    }
    fn reserve(&mut self, start: i64, end: i64) -> bool {
        let Some((l, r)) = self.range(start, end) else {
            return false;
        };
        let n = self.times.len() - 1;
        if self.maximum(1, 0, n, l, r, 0) >= 512 {
            return false;
        }
        self.add(1, 0, n, l, r);
        true
    }
    fn maximum(
        &self,
        node: usize,
        begin: usize,
        end: usize,
        l: usize,
        r: usize,
        inherited: usize,
    ) -> usize {
        if r <= begin || end <= l {
            return 0;
        }
        if l <= begin && end <= r {
            return self.max[node] + inherited;
        }
        let middle = (begin + end) / 2;
        self.maximum(node * 2, begin, middle, l, r, inherited + self.lazy[node])
            .max(self.maximum(node * 2 + 1, middle, end, l, r, inherited + self.lazy[node]))
    }
    fn add(&mut self, node: usize, begin: usize, end: usize, l: usize, r: usize) {
        if r <= begin || end <= l {
            return;
        }
        if l <= begin && end <= r {
            self.max[node] += 1;
            self.lazy[node] += 1;
            return;
        }
        let middle = (begin + end) / 2;
        self.add(node * 2, begin, middle, l, r);
        self.add(node * 2 + 1, middle, end, l, r);
        self.max[node] = self.lazy[node] + self.max[node * 2].max(self.max[node * 2 + 1]);
    }
}
impl RubyFrames {
    pub(crate) fn set_frame_size(&mut self, viewport: [u32; 2]) -> bool {
        if self.viewport == viewport {
            return false;
        }
        self.viewport = viewport;
        self.sized.clear();
        self.resized = true;
        true
    }
    fn prepare(&mut self, cues: &[Cue]) -> Vec<Arc<PacketEvent>> {
        self.placements.clear();
        self.visibility.clear();
        // The overwhelmingly common ASS path needs no ruby bookkeeping.
        if cues.iter().all(|cue| cue.webvtt.is_none()) {
            self.ids.clear();
            self.sized.clear();
            return cues.iter().filter_map(|cue| cue.ass.clone()).collect();
        }
        let base_ids: HashSet<_> = cues
            .iter()
            .filter_map(|c| c.ass.as_ref().map(|e| e.read_order))
            .collect();
        for ruby in cues.iter().filter_map(|cue| cue.webvtt.as_ref()) {
            if !ruby.visibility.is_empty() {
                self.visibility
                    .insert(ruby.base.read_order, ruby.visibility.clone());
            }
        }
        self.ids
            .retain(|(id, _), annotation| base_ids.contains(id) && !base_ids.contains(annotation));
        // Native layout admits 512 simultaneous events in insertion order. Put
        // every original cue first; supplemental ruby can only use spare slots.
        let active: HashSet<_> = cues
            .iter()
            .filter_map(|c| c.webvtt.as_ref())
            .map(|r| Arc::as_ptr(&r.base) as usize)
            .collect();
        self.sized.retain(|key, _| active.contains(key));
        let mut packets: Vec<_> = cues
            .iter()
            .filter_map(|cue| {
                cue.webvtt
                    .as_ref()
                    .map(|r| {
                        let key = Arc::as_ptr(&r.base) as usize;
                        self.sized
                            .entry(key)
                            .or_insert_with(|| {
                                let packet = if r.sizing.changes_at(self.viewport) {
                                    let mut packet = r.base.as_ref().clone();
                                    r.sizing.apply(&mut packet.event.spans, self.viewport);
                                    Arc::new(packet)
                                } else {
                                    r.base.clone()
                                };
                                (r.base.clone(), packet)
                            })
                            .1
                            .clone()
                    })
                    .or_else(|| cue.ass.clone())
            })
            .collect();
        if cues
            .iter()
            .all(|c| c.webvtt.as_ref().is_none_or(|r| r.annotations.is_empty()))
        {
            return packets;
        }
        let mut budget = IntervalBudget::new(&packets);
        for cue in cues {
            let Some(ruby) = &cue.webvtt else { continue };
            for (index, annotation) in ruby.annotations.iter().enumerate() {
                if !budget.reserve(ruby.base.start_ms, ruby.base.end_ms) {
                    continue;
                }
                let key = (ruby.base.read_order, index);
                let id = if let Some(id) = self.ids.get(&key) {
                    *id
                } else {
                    while self.next.is_some_and(|id| base_ids.contains(&id)) {
                        self.next = self.next.and_then(|id| id.checked_sub(1));
                    }
                    // Preserve the readable base if this stream has consumed all IDs.
                    let Some(id) = self.next else { continue };
                    self.next = id.checked_sub(1);
                    self.ids.insert(key, id);
                    id
                };
                let base = ruby.base.as_ref();
                if !annotation.visibility.is_empty() {
                    self.visibility
                        .insert(id, Arc::new(annotation.visibility.clone()));
                }
                let mut spans = vec![Span::Tags(vec![
                    Tag::Alignment(Some(Alignment::Numpad(7))),
                    Tag::Position { x: 0.0, y: 0.0 },
                    Tag::FontSize(FontSizeChange::Set(24.0)),
                ])];
                spans.extend(annotation.spans.iter().cloned());
                annotation
                    .sizing
                    .clone()
                    .shifted(1)
                    .apply(&mut spans, self.viewport);
                // Do not clone the base text/spans: large ruby cues have many RTs.
                packets.push(Arc::new(PacketEvent {
                    read_order: id,
                    start_ms: base.start_ms,
                    end_ms: base.end_ms,
                    event: rpv_ass::Event {
                        kind: base.event.kind,
                        layer: base.event.layer,
                        start_cs: base.event.start_cs,
                        end_cs: base.event.end_cs,
                        style: base.event.style.clone(),
                        name: String::new(),
                        margin_l: 0,
                        margin_r: 0,
                        margin_v: 0,
                        effect: String::new(),
                        text: format!("ruby:{}:{index}", base.read_order),
                        spans,
                    },
                }));
                self.placements.push(Placement {
                    base: ruby.base.read_order,
                    annotation: id,
                    start: annotation.start,
                    end: annotation.end,
                });
            }
        }
        packets
    }
    pub fn sync_events(&mut self, renderer: &mut rpv_assrender::Renderer, cues: &[Cue]) {
        let had_annotations = !self.placements.is_empty();
        let packets = self.prepare(cues);
        let resized = std::mem::take(&mut self.resized) && !self.sized.is_empty();
        if had_annotations || !self.placements.is_empty() || resized {
            // ReadOrder deduplication assumes an event never changes identity.
            // Supplemental IDs can yield to newly arriving original cues, so
            // reset only ruby snapshots; keep fonts and renderer mask caches.
            renderer.clear_events();
        }
        renderer.sync_events(&packets.iter().map(Arc::as_ref).collect::<Vec<_>>());
    }
    pub fn is_empty(&self) -> bool {
        self.placements.is_empty() && self.visibility.is_empty()
    }
    pub(crate) fn paint(&self, frame: &mut LayoutFrame, time: i64) {
        // Visibility must not split shaping runs or change line breaking. Keep
        // the original collision/placement boxes and remove paint only after
        // shaping, bidi and ruby placement have completed.
        for event in &mut frame.events {
            let Some(spans) = self.visibility.get(&(event.read_order as u32)) else {
                continue;
            };
            let mut indexes = event.text_indexes.iter();
            event.glyphs.retain(|_| {
                indexes
                    .next()
                    .is_none_or(|index| visibility::visible(spans, *index, time.max(0) as u64))
            });
            event
                .text_indexes
                .retain(|index| visibility::visible(spans, *index, time.max(0) as u64));
        }
    }
    pub fn place(&self, frame: &mut LayoutFrame) {
        let events: HashMap<_, _> = frame
            .events
            .iter()
            .enumerate()
            .map(|(i, e)| (e.read_order as u32, i))
            .collect();
        let mut hidden = HashSet::new();
        for placement in &self.placements {
            let Some(&annotation) = events.get(&placement.annotation) else {
                continue;
            };
            let Some(&base) = events.get(&placement.base) else {
                hidden.insert(placement.annotation);
                continue;
            };
            let mut bounds: Option<(i32, i32, i32, i32)> = None;
            for (glyph, index) in frame.events[base]
                .glyphs
                .iter()
                .zip(&frame.events[base].text_indexes)
            {
                if *index < placement.start || *index >= placement.end {
                    continue;
                }
                if let Some(r) = glyph.ink {
                    bounds = Some(bounds.map_or(
                        (r.x, r.y, r.right(), r.bottom()),
                        |(l, t, right, bottom)| {
                            (
                                l.min(r.x),
                                t.min(r.y),
                                right.max(r.right()),
                                bottom.max(r.bottom()),
                            )
                        },
                    ));
                }
            }
            let Some((left, top, right, _)) = bounds else {
                hidden.insert(placement.annotation);
                continue;
            };
            let clip: Option<Clip> = frame.events[base].clip.clone();
            let e = &mut frame.events[annotation];
            // EventLayout::ink includes libass bitmap allocation padding. Ruby aligns
            // the actual outlines, not those padded allocation rectangles.
            let Some(ink) = e.glyphs.iter().filter_map(|g| g.ink).reduce(|a, b| {
                let x = a.x.min(b.x);
                let y = a.y.min(b.y);
                Rect {
                    x,
                    y,
                    width: a.right().max(b.right()) - x,
                    height: a.bottom().max(b.bottom()) - y,
                }
            }) else {
                continue;
            };
            let dx = (left as f64 + right as f64 - 2.0 * ink.x as f64 - ink.width as f64) / 2.0;
            let dy = top as f64 - 2.0 - ink.bottom() as f64;
            let shift = |r: &mut Rect| {
                r.x += dx.round() as i32;
                r.y += dy.round() as i32;
            };
            for glyph in &mut e.glyphs {
                glyph.x += dx;
                glyph.y += dy;
                glyph.center_x += dx;
                glyph.center_y += dy;
                glyph.karaoke.word_left += dx;
                glyph.karaoke.word_right += dx;
                if let Some(ink) = &mut glyph.ink {
                    shift(ink);
                }
            }
            shift(&mut e.ink);
            shift(&mut e.rect);
            e.clip = clip;
        }
        frame
            .events
            .retain(|event| !hidden.contains(&(event.read_order as u32)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod allocation {
        use std::{
            alloc::{GlobalAlloc, Layout, System},
            cell::Cell,
        };
        thread_local! { static BYTES: Cell<Option<usize>> = const { Cell::new(None) }; }
        struct Counter;
        fn charge(size: usize) {
            let _ = BYTES.try_with(|b| {
                if let Some(n) = b.get() {
                    b.set(Some(n.saturating_add(size)));
                }
            });
        }
        unsafe impl GlobalAlloc for Counter {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                charge(layout.size());
                unsafe { System.alloc(layout) }
            }
            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                unsafe { System.dealloc(ptr, layout) }
            }
            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
                charge(size);
                unsafe { System.realloc(ptr, layout, size) }
            }
        }
        #[global_allocator]
        static ALLOCATOR: Counter = Counter;
        pub fn measure<T>(f: impl FnOnce() -> T) -> (T, usize) {
            BYTES.with(|b| b.set(Some(0)));
            let result = f();
            let bytes = BYTES.with(|b| b.replace(None).unwrap());
            (result, bytes)
        }
    }
    #[test]
    fn preparing_annotations_does_not_clone_the_entire_base_per_annotation() {
        let mut first = cue(1);
        let ruby = Arc::get_mut(first.webvtt.as_mut().unwrap()).unwrap();
        ruby.annotations = vec![ruby.annotations[0].clone(); 400];
        Arc::make_mut(&mut ruby.base).event.spans = vec![Span::Text("x".repeat(1024)); 512];
        let mut frames = RubyFrames::default();
        let (packets, bytes) = allocation::measure(|| frames.prepare(&[first]));
        eprintln!(
            "ruby preparation: {} annotations, {bytes} allocated bytes",
            packets.len() - 1
        );
        assert_eq!(packets.len(), 401);
        assert!(
            bytes < 16 * 1024 * 1024,
            "annotations cloned unrelated base text: {bytes} bytes"
        );
    }
    fn cue(order: u32) -> Cue {
        let packet = rpv_core::Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: Some(1000),
            keyframe: true,
            data: format!("{order},0,Default,,0,0,0,,base").into_bytes(),
        };
        let mut cue =
            crate::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap();
        cue.webvtt = RubyLayout::new(
            cue.ass.as_ref().unwrap(),
            vec![Span::Text("base".into())],
            vec![Ruby {
                start: 0,
                end: 4,
                spans: vec![Span::Text("note".into())],
                sizing: Sizing::default(),
                visibility: vec![],
            }],
            Sizing::default(),
            vec![],
        );
        cue
    }
    #[test]
    fn simultaneous_budget_uses_half_open_intervals_and_every_overlapping_segment() {
        let mut events: Vec<_> = (0..511).map(|id| cue(id).ass.unwrap()).collect();
        let mut touching = cue(511).ass.unwrap();
        Arc::make_mut(&mut touching).start_ms = 1000;
        Arc::make_mut(&mut touching).end_ms = 2000;
        events.push(touching);
        let mut budget = IntervalBudget::new(&events);
        assert!(budget.reserve(0, 2000));
        assert!(!budget.reserve(0, 1000));
        assert!(
            budget.reserve(1000, 2000),
            "an event ending at1000 cannot consume slots at1000"
        );
        assert!(
            !budget.reserve(0, 2000),
            "one saturated segment must reject the entire annotation"
        );
    }
    #[test]
    fn inactive_history_cannot_consume_the_simultaneous_ruby_budget() {
        let mut cues = vec![];
        for index in 0..513 {
            let mut c = cue(index);
            let source = Arc::make_mut(c.ass.as_mut().unwrap());
            source.start_ms = i64::from(index) * 200;
            source.end_ms = source.start_ms + 200;
            if index == 512 {
                let ruby = Arc::get_mut(c.webvtt.as_mut().unwrap()).unwrap();
                let base = Arc::make_mut(&mut ruby.base);
                base.start_ms = source.start_ms;
                base.end_ms = source.end_ms;
            } else {
                c.webvtt = None;
            }
            cues.push(c);
        }
        let mut frames = RubyFrames::default();
        let mut r = rpv_assrender::Renderer::new(
            &rpv_ass::parse_script(super::super::HEADER),
            rpv_assrender::FontSelector::new(&[], &[]),
        );
        frames.sync_events(&mut r, &cues);
        let layout = r.layout(102500);
        assert_eq!(
            layout.events.len(),
            2,
            "expired cues exhausted a simultaneous-event budget"
        );
    }
    #[test]
    fn annotation_budget_keeps_every_original_base_first() {
        let mut first = cue(1);
        let ruby = Arc::get_mut(first.webvtt.as_mut().unwrap()).unwrap();
        ruby.annotations = vec![ruby.annotations[0].clone(); 511];
        let second = cue(2);
        let mut frames = RubyFrames::default();
        let packets = frames.prepare(&[first, second]);
        let mut r = rpv_assrender::Renderer::new(
            &rpv_ass::parse_script(super::super::HEADER),
            rpv_assrender::FontSelector::new(&[], &[]),
        );
        r.sync_events(&packets.iter().map(Arc::as_ref).collect::<Vec<_>>());
        let layout = r.layout(100);
        assert!(
            layout.events.iter().any(|e| e.read_order == 2),
            "ruby budget hid a simultaneous original cue"
        );
    }
    #[test]
    fn missing_base_ink_cannot_leave_an_annotation_at_the_origin() {
        let mut first = cue(1);
        let ruby = Arc::get_mut(first.webvtt.as_mut().unwrap()).unwrap();
        Arc::make_mut(&mut ruby.base).event.spans = vec![Span::Text(" ".into())];
        let mut frames = RubyFrames::default();
        let packets = frames.prepare(&[first]);
        let mut r = rpv_assrender::Renderer::new(
            &rpv_ass::parse_script(super::super::HEADER),
            rpv_assrender::FontSelector::new(&[], &[]),
        );
        r.sync_events(&packets.iter().map(Arc::as_ref).collect::<Vec<_>>());
        let mut layout = r.layout(100);
        frames.place(&mut layout);
        assert!(
            r.render_layout(&layout).images.is_empty(),
            "orphan annotation rendered without any base ink"
        );
    }
    #[test]
    fn an_arriving_base_replaces_the_previous_annotation_in_the_renderer() {
        let first = cue(1);
        let mut frames = RubyFrames::default();
        let mut r = rpv_assrender::Renderer::new(
            &rpv_ass::parse_script(super::super::HEADER),
            rpv_assrender::FontSelector::new(&[], &[]),
        );
        frames.sync_events(&mut r, std::slice::from_ref(&first));
        let initial = r.layout(100);
        let base_size = initial
            .events
            .iter()
            .find(|e| e.read_order == 1)
            .unwrap()
            .glyphs[0]
            .size;
        let annotation = initial
            .events
            .iter()
            .find(|e| e.read_order != 1)
            .unwrap()
            .read_order as u32;
        frames.sync_events(&mut r, &[first, cue(annotation)]);
        let next = r.layout(100);
        let arriving = next
            .events
            .iter()
            .find(|e| e.read_order == annotation as usize)
            .unwrap();
        assert!(
            (arriving.glyphs[0].size - base_size).abs() < 0.01,
            "renderer retained a half-sized RT in place of the arriving base"
        );
    }
    #[test]
    fn arriving_base_cannot_reuse_an_annotation_read_order() {
        let mut frames = RubyFrames::default();
        let first = cue(1);
        let initial = frames.prepare(std::slice::from_ref(&first));
        let annotation_id = initial[1].read_order;
        let arriving = cue(annotation_id);
        let packets = frames.prepare(&[first, arriving]);
        let ids: HashSet<_> = packets.iter().map(|p| p.read_order).collect();
        assert_eq!(
            ids.len(),
            packets.len(),
            "sync_events would silently deduplicate the base or annotation"
        );
    }
    #[test]
    fn annotation_id_exhaustion_keeps_the_base_without_panicking() {
        let mut frames = RubyFrames {
            next: Some(0),
            ..Default::default()
        };
        let packets = frames.prepare(&[cue(0)]);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].read_order, 0);
    }
}
