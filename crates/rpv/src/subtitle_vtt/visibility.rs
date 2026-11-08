//! Inherited visibility changes painting without removing the text's layout.
use super::{Cue, Declaration, Node, Sheet, Tree, Work, at};
use std::{collections::BTreeSet, sync::Arc};

pub(super) type Timeline = Arc<Vec<(u64, bool)>>;

#[derive(Clone, Debug)]
pub(crate) struct PaintSpan {
    pub start: usize,
    pub end: usize,
    pub values: Timeline,
}

pub(crate) fn visible(spans: &[PaintSpan], index: usize, time: u64) -> bool {
    let next = spans.partition_point(|span| span.end <= index);
    spans
        .get(next)
        .is_none_or(|span| index < span.start || at(&span.values, time))
}

pub(super) fn root(sheet: &Sheet, cue: &Cue) -> Timeline {
    let value = sheet.rules.iter().rev().find_map(|rule| {
        let Declaration::Visibility(value) = rule.value else {
            return None;
        };
        let s = &rule.selector;
        ((s.root || s.tag == "*")
            && (s.tag.is_empty() || s.tag == "*")
            && s.classes.is_empty()
            && !s.past
            && !s.future
            && s.id
                .as_ref()
                .is_none_or(|id| cue.identifier.as_ref() == Some(id)))
        .then_some(value.unwrap_or(true))
    });
    Arc::new(vec![(cue.start_ms, value.unwrap_or(true))])
}

pub(super) fn timeline(
    tree: &Tree<'_>,
    node: &Node<'_>,
    parent: &Timeline,
    sheet: &Sheet,
    cue: &Cue,
    work: &mut Work,
) -> Timeline {
    let mut matching = vec![];
    for rule in sheet.rules.iter().rev() {
        if !work.step() {
            break;
        }
        let s = &rule.selector;
        if matches!(rule.value, Declaration::Visibility(_))
            && !s.root
            && (s.tag.is_empty() || s.tag == "*" || s.tag == node.tag)
            && s.classes
                .iter()
                .all(|c| work.step() && node.class_set.contains(c.as_str()))
        {
            matching.push(rule);
        }
    }
    if matching.is_empty() {
        return parent.clone();
    }
    let (before, after) = tree.times(node);
    let mut boundaries = BTreeSet::from([cue.start_ms]);
    if matching.iter().any(|r| r.selector.future)
        && let Some(time) = before
    {
        boundaries.insert(time);
    }
    if matching.iter().any(|r| r.selector.past)
        && let Some(time) = after
    {
        boundaries.insert(time.saturating_add(1));
    }
    let own: Vec<_> = boundaries
        .into_iter()
        .filter(|time| *time >= cue.start_ms && *time < cue.end_ms)
        .map(|time| {
            let value = matching
                .iter()
                .find_map(|rule| {
                    let s = &rule.selector;
                    if (!s.past || after.is_some_and(|t| t < time))
                        && (!s.future || before.is_some_and(|t| t > time))
                        && let Declaration::Visibility(value) = rule.value
                    {
                        return Some(value);
                    }
                    None
                })
                .flatten();
            (time, value)
        })
        .collect();
    if own.iter().all(|(_, value)| *value == own[0].1) {
        return own[0].1.map_or_else(
            || parent.clone(),
            |value| Arc::new(vec![(cue.start_ms, value)]),
        );
    }
    let boundaries: BTreeSet<_> = own
        .iter()
        .map(|(t, _)| *t)
        .chain(parent.iter().map(|(t, _)| *t))
        .collect();
    let mut result = vec![];
    for time in boundaries {
        let value = at(&own, time).unwrap_or_else(|| at(parent, time));
        if result.last().is_none_or(|(_, old)| *old != value) {
            result.push((time, value));
        }
    }
    Arc::new(result)
}
