//! Per-surface HDR transactions. This module cannot change a monitor's global state.
use rpv_image::{OutputTransfer, Target};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutputKey {
    pub id: u32,
    pub revision: u64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputDescription {
    pub key: OutputKey,
    pub ready: bool,
    pub primaries: u16,
    pub transfer: u16,
    pub peak_nits: f64,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SurfaceSupport {
    pub hdr10: bool,
    pub metadata: bool,
    pub float_pipeline: bool,
}
/// Surface support is output-specific even when the window size does not change.
#[derive(Default)]
pub struct SupportCache {
    output: Option<OutputKey>,
    support: SurfaceSupport,
}
impl SupportCache {
    pub fn invalidate(&mut self) {
        self.output = None;
        self.support = SurfaceSupport::default();
    }
    pub fn get<E>(
        &mut self,
        output: Option<OutputKey>,
        query: impl FnOnce() -> Result<SurfaceSupport, E>,
    ) -> Result<SurfaceSupport, E> {
        let Some(key) = output else {
            self.output = None;
            self.support = SurfaceSupport::default();
            return Ok(self.support);
        };
        if self.output != Some(key) {
            self.output = None;
            self.support = SurfaceSupport::default();
            self.support = query()?;
            self.output = Some(key);
        }
        Ok(self.support)
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Source {
    pub transfer: u16,
    pub max_cll: Option<u32>,
    pub max_fall: Option<u32>,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Request {
    pub enabled: bool,
    pub quality: bool,
    pub fullscreen: bool,
    pub source: Source,
    pub output: Option<OutputDescription>,
    pub support: SurfaceSupport,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Sdr,
    Hdr10Pq,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metadata {
    pub primaries: [[f32; 2]; 3],
    pub white: [f32; 2],
    pub min_nits: f32,
    pub max_nits: f32,
    pub max_cll: f32,
    pub max_fall: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub encoding: Encoding,
    pub target: Target,
    pub metadata: Option<Metadata>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            encoding: Encoding::Sdr,
            target: Target::sdr(203.0),
            metadata: None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceState {
    pub generation: u64,
    pub config: Config,
}
pub struct ApplyFailure<E> {
    pub error: E,
    pub changed_to: Option<u64>,
}
pub trait Backend {
    type Error: std::fmt::Display;
    fn observed(&self) -> SurfaceState;
    /// Reject stale generations. Report a changed generation even on partial failure.
    fn apply(
        &mut self,
        expected_generation: u64,
        config: Config,
    ) -> Result<SurfaceState, ApplyFailure<Self::Error>>;
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Sdr,
    Entering,
    Hdr,
    Restoring,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Hdr,
    Restored,
    OwnershipLost,
    FellBack(String),
}
#[derive(Clone, Copy)]
struct Lease {
    output: OutputKey,
    generation: u64,
    original: Config,
    applied: Config,
}
#[derive(Default)]
pub struct HdrOutput {
    state: State,
    lease: Option<Lease>,
    inhibited: Option<OutputKey>,
}
impl HdrOutput {
    pub fn owns_surface(&self, generation: u64) -> bool {
        self.lease
            .is_some_and(|lease| lease.generation == generation)
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn reconcile<B: Backend>(
        &mut self,
        request: Request,
        backend: &mut B,
    ) -> Result<Outcome, String> {
        let desired = desired(request);
        if desired.is_none() {
            self.inhibited = None;
        }
        if self.inhibited.is_some() && self.inhibited == desired.map(|v| v.0) {
            return Ok(Outcome::OwnershipLost);
        }
        if let Some(lease) = self.lease
            && backend.observed().generation != lease.generation
        {
            self.disconnected();
            self.inhibited = desired.map(|v| v.0);
            return Ok(Outcome::OwnershipLost);
        }
        if let Some(lease) = self.lease {
            if desired == Some((lease.output, lease.applied)) && self.state == State::Hdr {
                return Ok(Outcome::Unchanged);
            }
            if desired.is_none_or(|(output, _)| output != lease.output)
                || self.state == State::Restoring
            {
                let restored = self.restore(backend)?;
                if restored == Outcome::OwnershipLost {
                    self.inhibited = desired.map(|v| v.0);
                    return Ok(restored);
                }
                if desired.is_none() {
                    return Ok(restored);
                }
            }
        }
        let Some((output, config)) = desired else {
            return Ok(Outcome::Unchanged);
        };
        let observed = backend.observed();
        let original = match self.lease {
            Some(lease) => lease.original,
            None if observed.config.encoding == Encoding::Sdr => observed.config,
            None => {
                self.inhibited = Some(output);
                return Ok(Outcome::OwnershipLost);
            }
        };
        self.state = State::Entering;
        let applied = backend.apply(observed.generation, config);
        let (generation, failure) = match applied {
            Ok(state) if state == backend.observed() && state.config == config => {
                (state.generation, None)
            }
            Ok(state) => (
                state.generation,
                Some("surface did not confirm the requested color state".to_owned()),
            ),
            Err(failure) => (
                failure.changed_to.unwrap_or(observed.generation),
                Some(failure.error.to_string()),
            ),
        };
        if backend.observed().generation != generation {
            self.disconnected();
            self.inhibited = Some(output);
            return Ok(Outcome::OwnershipLost);
        }
        self.lease = Some(Lease {
            output,
            generation,
            original,
            applied: config,
        });
        if let Some(error) = failure {
            let restored = self.restore(backend)?;
            self.inhibited = Some(output);
            if restored == Outcome::OwnershipLost {
                return Ok(restored);
            }
            return Ok(Outcome::FellBack(error));
        }
        self.state = State::Hdr;
        Ok(Outcome::Hdr)
    }
    fn restore<B: Backend>(&mut self, backend: &mut B) -> Result<Outcome, String> {
        let Some(mut lease) = self.lease else {
            return Ok(Outcome::Unchanged);
        };
        if backend.observed().generation != lease.generation {
            self.disconnected();
            return Ok(Outcome::OwnershipLost);
        }
        self.state = State::Restoring;
        match backend.apply(lease.generation, lease.original) {
            Ok(state) if state == backend.observed() && state.config == lease.original => {
                self.disconnected();
                Ok(Outcome::Restored)
            }
            Ok(state) => {
                lease.generation = state.generation;
                self.lease = Some(lease);
                Err("surface did not confirm restoration".into())
            }
            Err(failure) => {
                if let Some(generation) = failure.changed_to {
                    lease.generation = generation;
                    self.lease = Some(lease);
                }
                Err(failure.error.to_string())
            }
        }
    }
    /// Adopt only a recreation performed by this renderer with identical color state.
    pub fn recreated(&mut self, previous: u64, current: SurfaceState) -> bool {
        if let Some(lease) = self.lease.as_mut()
            && lease.generation == previous
            && current.config == lease.applied
        {
            lease.generation = current.generation;
            return true;
        }
        false
    }
    /// Connection loss destroys the owned surface; never write to a replacement surface.
    pub fn disconnected(&mut self) {
        self.lease = None;
        self.state = State::Sdr;
    }
}

fn desired(request: Request) -> Option<(OutputKey, Config)> {
    let output = request.output?;
    if !request.enabled
        || !request.quality
        || !request.fullscreen
        || !matches!(request.source.transfer, 16 | 18)
        || !request.support.hdr10
        || !request.support.metadata
        || !request.support.float_pipeline
        || !output.ready
        || output.primaries != 9
        || !matches!(output.transfer, 16 | 18)
        || !output.peak_nits.is_finite()
        || output.peak_nits <= 203.0
        || output.peak_nits > 10000.0
    {
        return None;
    }
    let max_nits = output.peak_nits as f32;
    let max_cll = request.source.max_cll.unwrap_or(0) as f32;
    let max_cll = max_cll.min(max_nits);
    let max_fall = (request.source.max_fall.unwrap_or(0) as f32).min(if max_cll > 0.0 {
        max_cll
    } else {
        max_nits
    });
    Some((
        output.key,
        Config {
            encoding: Encoding::Hdr10Pq,
            target: Target {
                primaries: 9,
                transfer: OutputTransfer::H273(16),
                black_nits: 0.0,
                peak_nits: output.peak_nits,
                bit_depth: 10,
            },
            metadata: Some(Metadata {
                primaries: [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]],
                white: [0.3127, 0.3290],
                min_nits: 0.0,
                max_nits,
                max_cll,
                max_fall,
            }),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Sim {
        surface: SurfaceState,
        calls: Vec<Config>,
        fail: Option<(bool, bool)>,
        fail_restore: bool,
        lie: bool,
    }
    impl Default for Sim {
        fn default() -> Self {
            Self {
                surface: SurfaceState {
                    generation: 1,
                    config: Config::default(),
                },
                calls: vec![],
                fail: None,
                fail_restore: false,
                lie: false,
            }
        }
    }
    impl Backend for Sim {
        type Error = &'static str;
        fn observed(&self) -> SurfaceState {
            self.surface
        }
        fn apply(
            &mut self,
            expected: u64,
            config: Config,
        ) -> Result<SurfaceState, ApplyFailure<Self::Error>> {
            if expected != self.surface.generation {
                return Err(ApplyFailure {
                    error: "stale generation",
                    changed_to: None,
                });
            }
            self.calls.push(config);
            if self.fail_restore && config.encoding == Encoding::Sdr {
                return Err(ApplyFailure {
                    error: "restore failed",
                    changed_to: None,
                });
            }
            if let Some((changed, foreign)) = self.fail.take() {
                let changed_to = if changed {
                    self.surface.generation += 1;
                    self.surface.config = config;
                    Some(self.surface.generation)
                } else {
                    None
                };
                if foreign {
                    self.surface.generation += 1;
                    self.surface.config = Config::default();
                }
                return Err(ApplyFailure {
                    error: "HDR apply failed",
                    changed_to,
                });
            }
            self.surface.generation += 1;
            self.surface.config = config;
            if self.lie {
                self.surface.config.metadata = None;
            }
            Ok(self.surface)
        }
    }
    fn request() -> Request {
        Request {
            enabled: true,
            quality: true,
            fullscreen: true,
            source: Source {
                transfer: 16,
                max_cll: Some(2000),
                max_fall: Some(800),
            },
            output: Some(OutputDescription {
                key: OutputKey {
                    id: 11,
                    revision: 1,
                },
                ready: true,
                primaries: 9,
                transfer: 16,
                peak_nits: 600.0,
            }),
            support: SurfaceSupport {
                hdr10: true,
                metadata: true,
                float_pipeline: true,
            },
        }
    }
    #[test]
    fn changing_outputs_with_identical_geometry_refreshes_support_before_hdr_decision() {
        let mut cache = SupportCache::default();
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        let mut r = request();
        let a = r.output.unwrap().key;
        r.support = cache
            .get(Some(a), || Ok::<_, ()>(SurfaceSupport::default()))
            .unwrap();
        assert_eq!(c.reconcile(r, &mut b).unwrap(), Outcome::Unchanged);
        let mut next = a;
        next.id += 1;
        r.output.as_mut().unwrap().key = next;
        r.support = cache
            .get(Some(next), || Ok::<_, ()>(request().support))
            .unwrap();
        assert_eq!(c.reconcile(r, &mut b).unwrap(), Outcome::Hdr);
        cache
            .get(Some(next), || -> Result<SurfaceSupport, ()> {
                panic!("unchanged output must not query WSI every frame")
            })
            .unwrap();
        let mut revision = next;
        revision.revision += 1;
        assert!(
            cache
                .get(Some(revision), || Err::<SurfaceSupport, _>("query failed"))
                .is_err()
        );
        let support = cache
            .get(Some(revision), || Ok::<_, ()>(SurfaceSupport::default()))
            .unwrap();
        assert!(!support.hdr10);
    }
    #[test]
    fn hdr_requires_confirmed_output_surface_fullscreen_and_content() {
        let r = request();
        let mut rejected = vec![];
        let mut v = r;
        v.enabled = false;
        rejected.push(v);
        v = r;
        v.quality = false;
        rejected.push(v);
        v = r;
        v.fullscreen = false;
        rejected.push(v);
        v = r;
        v.source.transfer = 1;
        rejected.push(v);
        v = r;
        v.output = None;
        rejected.push(v);
        v = r;
        v.output.as_mut().unwrap().ready = false;
        rejected.push(v);
        v = r;
        v.output.as_mut().unwrap().transfer = 1;
        rejected.push(v);
        v = r;
        v.output.as_mut().unwrap().primaries = 1;
        rejected.push(v);
        for peak in [0.0, 203.0, 10001.0, f64::NAN, f64::INFINITY] {
            v = r;
            v.output.as_mut().unwrap().peak_nits = peak;
            rejected.push(v);
        }
        v = r;
        v.support.hdr10 = false;
        rejected.push(v);
        v = r;
        v.support.metadata = false;
        rejected.push(v);
        v = r;
        v.support.float_pipeline = false;
        rejected.push(v);
        for r in rejected {
            let mut c = HdrOutput::default();
            let mut b = Sim::default();
            assert_eq!(c.reconcile(r, &mut b).unwrap(), Outcome::Unchanged);
            assert!(b.calls.is_empty());
            assert_eq!(c.state(), State::Sdr);
        }
    }
    #[test]
    fn enter_uses_pq_bt2020_ten_bits_and_rendered_metadata() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        assert_eq!(c.reconcile(request(), &mut b).unwrap(), Outcome::Hdr);
        assert_eq!(c.state(), State::Hdr);
        let config = b.surface.config;
        assert_eq!(config.encoding, Encoding::Hdr10Pq);
        assert_eq!(config.target.primaries, 9);
        assert_eq!(config.target.transfer, OutputTransfer::H273(16));
        assert_eq!(config.target.bit_depth, 10);
        assert_eq!(config.target.peak_nits, 600.0);
        let m = config.metadata.unwrap();
        assert_eq!((m.max_nits, m.max_cll, m.max_fall), (600.0, 600.0, 600.0));
        assert_eq!(m.white, [0.3127, 0.3290]);
        assert_eq!(c.reconcile(request(), &mut b).unwrap(), Outcome::Unchanged);
        assert_eq!(b.calls.len(), 1);
    }
    #[test]
    fn every_exit_restores_the_exact_captured_sdr_state() {
        for reason in 0..5 {
            let mut c = HdrOutput::default();
            let mut b = Sim::default();
            b.surface.config.target.peak_nits = 100.0;
            let original = b.surface.config;
            c.reconcile(request(), &mut b).unwrap();
            let mut r = request();
            match reason {
                0 => r.fullscreen = false,
                1 => r.source.transfer = 1,
                2 => r.output = None,
                3 => r.enabled = false,
                _ => r.support.hdr10 = false,
            }
            assert_eq!(c.reconcile(r, &mut b).unwrap(), Outcome::Restored);
            assert_eq!(b.surface.config, original);
            assert_eq!(c.state(), State::Sdr);
        }
    }
    #[test]
    fn monitor_change_restores_before_acquiring_the_next_output() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        let mut r = request();
        r.output.as_mut().unwrap().key.id = 12;
        r.output.as_mut().unwrap().peak_nits = 1000.0;
        assert_eq!(c.reconcile(r, &mut b).unwrap(), Outcome::Hdr);
        assert_eq!(
            b.calls.iter().map(|c| c.encoding).collect::<Vec<_>>(),
            vec![Encoding::Hdr10Pq, Encoding::Sdr, Encoding::Hdr10Pq]
        );
        assert_eq!(b.surface.config.target.peak_nits, 1000.0);
    }
    #[test]
    fn partial_enter_failure_falls_back_and_never_claims_hdr() {
        let mut c = HdrOutput::default();
        let mut b = Sim {
            fail: Some((true, false)),
            ..Default::default()
        };
        assert!(matches!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::FellBack(_)
        ));
        assert_eq!(b.surface.config.encoding, Encoding::Sdr);
        assert_eq!(c.state(), State::Sdr);
        assert_eq!(b.calls.len(), 2);
    }
    #[test]
    fn stale_lease_and_foreign_changes_are_never_overwritten() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        b.surface.generation += 1;
        let original = b.surface;
        assert_eq!(
            c.reconcile(Request::default(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(b.surface, original);
        assert_eq!(b.calls.len(), 1);
        let mut c = HdrOutput::default();
        let mut b = Sim {
            fail: Some((true, true)),
            ..Default::default()
        };
        assert_eq!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(b.calls.len(), 1);
    }
    #[test]
    fn only_an_owned_same_color_resize_can_refresh_the_lease() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        let old = b.surface.generation;
        b.surface.generation += 1;
        assert!(c.recreated(old, b.surface));
        assert_eq!(
            c.reconcile(Request::default(), &mut b).unwrap(),
            Outcome::Restored
        );
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        let old = b.surface.generation;
        b.surface.generation += 1;
        b.surface.config.target.peak_nits = 400.0;
        assert!(!c.recreated(old, b.surface));
        assert_eq!(
            c.reconcile(Request::default(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
    }
    #[test]
    fn failed_restore_remains_visible_and_disconnect_relinquishes_ownership() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        b.fail_restore = true;
        assert!(c.reconcile(Request::default(), &mut b).is_err());
        assert_eq!(c.state(), State::Restoring);
        c.disconnected();
        assert_eq!(c.state(), State::Sdr);
    }
    #[test]
    fn loss_of_ownership_during_failure_recovery_is_not_reported_as_sdr() {
        struct Race {
            inner: Sim,
            reads: std::cell::Cell<u32>,
        }
        impl Backend for Race {
            type Error = &'static str;
            fn observed(&self) -> SurfaceState {
                let n = self.reads.get() + 1;
                self.reads.set(n);
                let mut state = self.inner.observed();
                if n >= 3 {
                    state.generation += 1;
                }
                state
            }
            fn apply(
                &mut self,
                g: u64,
                c: Config,
            ) -> Result<SurfaceState, ApplyFailure<Self::Error>> {
                self.inner.apply(g, c)
            }
        }
        let mut c = HdrOutput::default();
        let mut b = Race {
            inner: Sim {
                fail: Some((true, false)),
                ..Default::default()
            },
            reads: std::cell::Cell::new(0),
        };
        assert_eq!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(c.state(), State::Sdr);
        assert_eq!(b.inner.calls.len(), 1);
    }
    #[test]
    fn monitor_change_race_cannot_reacquire_external_sdr_on_next_refresh() {
        struct Race {
            inner: std::cell::RefCell<Sim>,
            reads: std::cell::Cell<u32>,
        }
        impl Backend for Race {
            type Error = &'static str;
            fn observed(&self) -> SurfaceState {
                let n = self.reads.get() + 1;
                self.reads.set(n);
                if n == 2 {
                    let mut b = self.inner.borrow_mut();
                    b.surface.generation += 1;
                    b.surface.config = Config::default();
                }
                self.inner.borrow().observed()
            }
            fn apply(
                &mut self,
                g: u64,
                c: Config,
            ) -> Result<SurfaceState, ApplyFailure<Self::Error>> {
                self.inner.get_mut().apply(g, c)
            }
        }
        let mut c = HdrOutput::default();
        let mut sim = Sim::default();
        c.reconcile(request(), &mut sim).unwrap();
        let mut b = Race {
            inner: std::cell::RefCell::new(sim),
            reads: std::cell::Cell::new(0),
        };
        let mut next = request();
        next.output.as_mut().unwrap().key.id += 1;
        assert_eq!(c.reconcile(next, &mut b).unwrap(), Outcome::OwnershipLost);
        assert_eq!(c.reconcile(next, &mut b).unwrap(), Outcome::OwnershipLost);
        assert_eq!(b.inner.borrow().calls.len(), 1);
    }
    #[test]
    fn foreign_sdr_change_is_not_overwritten_on_the_next_refresh() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        b.surface.generation += 1;
        b.surface.config = Config::default();
        let calls = b.calls.len();
        assert_eq!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(b.calls.len(), calls);
        c.reconcile(Request::default(), &mut b).unwrap();
        assert_eq!(c.reconcile(request(), &mut b).unwrap(), Outcome::Hdr);
    }
    #[test]
    fn lifecycle_simulation_reports_observed_states_without_claiming_physical_hdr() {
        let mut controller = HdrOutput::default();
        let mut backend = Sim::default();
        backend.surface.config.target.peak_nits = 100.0;
        let original = backend.surface.config;
        let mut events = vec![];
        let mut record = |name: &str, controller: &HdrOutput, backend: &Sim, outcome: &Outcome| {
            events.push(serde_json::json!({"scenario":name,"controller":format!("{:?}",controller.state()),"outcome":format!("{outcome:?}"),"encoding":format!("{:?}",backend.surface.config.encoding),"generation":backend.surface.generation,"peak_nits":backend.surface.config.target.peak_nits,"depth":backend.surface.config.target.bit_depth,"metadata_peak":backend.surface.config.metadata.map(|m|m.max_nits),"applies":backend.calls.len()}));
        };
        let r = request();
        let outcome = controller.reconcile(r, &mut backend).unwrap();
        assert_eq!(outcome, Outcome::Hdr);
        record("enter_fullscreen", &controller, &backend, &outcome);
        let mut exit = r;
        exit.fullscreen = false;
        let outcome = controller.reconcile(exit, &mut backend).unwrap();
        assert_eq!(backend.surface.config, original);
        record("exit_fullscreen", &controller, &backend, &outcome);
        let outcome = controller.reconcile(r, &mut backend).unwrap();
        record("sdr_to_hdr", &controller, &backend, &outcome);
        let mut sdr = r;
        sdr.source.transfer = 1;
        let outcome = controller.reconcile(sdr, &mut backend).unwrap();
        assert_eq!(backend.surface.config, original);
        record("hdr_to_sdr", &controller, &backend, &outcome);
        controller.reconcile(r, &mut backend).unwrap();
        let before = backend.calls.len();
        let mut other = r;
        other.output.as_mut().unwrap().key.id += 1;
        other.output.as_mut().unwrap().peak_nits = 1000.0;
        let outcome = controller.reconcile(other, &mut backend).unwrap();
        assert_eq!(backend.calls[before], original);
        assert_eq!(backend.calls[before + 1].target.peak_nits, 1000.0);
        record(
            "monitor_change_restores_first",
            &controller,
            &backend,
            &outcome,
        );
        let mut lost = other;
        lost.output = None;
        let outcome = controller.reconcile(lost, &mut backend).unwrap();
        assert_eq!(backend.surface.config, original);
        record("output_loss", &controller, &backend, &outcome);
        backend.fail = Some((true, false));
        let outcome = controller.reconcile(r, &mut backend).unwrap();
        assert!(matches!(outcome, Outcome::FellBack(_)));
        assert_eq!(backend.surface.config, original);
        record("partial_apply_failure", &controller, &backend, &outcome);
        controller
            .reconcile(Request::default(), &mut backend)
            .unwrap();
        controller.reconcile(r, &mut backend).unwrap();
        let outcome = controller
            .reconcile(Request::default(), &mut backend)
            .unwrap();
        assert_eq!(backend.surface.config, original);
        record("normal_close", &controller, &backend, &outcome);
        controller.reconcile(r, &mut backend).unwrap();
        backend.surface.generation += 1;
        backend.surface.config = original;
        let before = backend.calls.len();
        controller.reconcile(r, &mut backend).unwrap();
        let outcome = controller.reconcile(r, &mut backend).unwrap();
        assert_eq!(outcome, Outcome::OwnershipLost);
        assert_eq!(backend.calls.len(), before);
        record(
            "foreign_generation_preserved",
            &controller,
            &backend,
            &outcome,
        );
        controller.disconnected();
        assert_eq!(controller.state(), State::Sdr);
        if let Some(path) = std::env::var_os("RPV_HDR_SIMULATION_REPORT") {
            use std::io::Write;
            let report = serde_json::json!({"schema":1,"kind":"hdr-controller-simulation","physical_hdr":false,"actual_wsi":false,"forced_process_exit":false,"scenarios":events,"restoration_peak_nits":100.0});
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap()
                .write_all(serde_json::to_string_pretty(&report).unwrap().as_bytes())
                .unwrap();
        }
    }
    #[test]
    fn unowned_hdr_and_unconfirmed_effective_metadata_cannot_be_accepted() {
        let mut c = HdrOutput::default();
        let mut b = Sim::default();
        c.reconcile(request(), &mut b).unwrap();
        let hdr = b.surface;
        let mut stranger = HdrOutput::default();
        assert_eq!(
            stranger.reconcile(request(), &mut b).unwrap(),
            Outcome::OwnershipLost
        );
        assert_eq!(b.surface, hdr);
        let mut c = HdrOutput::default();
        let mut b = Sim {
            lie: true,
            ..Default::default()
        };
        assert!(matches!(
            c.reconcile(request(), &mut b).unwrap(),
            Outcome::FellBack(_)
        ));
        assert_eq!(c.state(), State::Sdr);
    }
}
