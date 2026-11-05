#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn movement_reveals_bar_and_timeout_hides_it_again() {
        let mut state = Visibility::default();
        assert!(!state.visible(std::time::Duration::ZERO));
        state.moved(std::time::Duration::from_secs(5));
        assert!(state.visible(std::time::Duration::from_millis(6999)));
        assert!(!state.visible(std::time::Duration::from_secs(7)));
        state.moved(std::time::Duration::from_secs(10));
        assert!(state.visible(std::time::Duration::from_secs(11)));
    }
}

#[derive(Default)]
pub struct Visibility {
    moved_at: Option<std::time::Duration>,
}
impl Visibility {
    pub fn moved(&mut self, now: std::time::Duration) {
        self.moved_at = Some(now);
    }
    pub fn visible(&self, now: std::time::Duration) -> bool {
        self.moved_at
            .is_some_and(|at| now.saturating_sub(at) < std::time::Duration::from_secs(2))
    }
}
