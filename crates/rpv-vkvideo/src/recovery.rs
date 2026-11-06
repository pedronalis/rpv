//! Decode errors conceal output until an independently decodable picture arrives.
#[derive(Default)]
pub(crate) struct Recovery {
    broken: bool,
}
impl Recovery {
    pub fn may_decode(&mut self, random_access: bool) -> bool {
        if random_access {
            self.broken = false;
        }
        !self.broken
    }
    pub fn status(&mut self, success: bool) {
        self.broken |= !success;
    }
    pub fn concealing(&self) -> bool {
        self.broken
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_status_blocks_dependent_pictures_until_random_access() {
        let mut r = Recovery::default();
        assert!(r.may_decode(false));
        r.status(true);
        assert!(!r.concealing());
        r.status(false);
        assert!(r.concealing());
        assert!(!r.may_decode(false));
        r.status(true);
        assert!(!r.may_decode(false));
        assert!(r.may_decode(true));
        assert!(!r.concealing());
        r.status(false);
        assert!(r.concealing());
        assert!(!r.may_decode(false));
        assert!(r.may_decode(true));
    }
}
