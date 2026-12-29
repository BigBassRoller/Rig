use crate::engine::{op, Engine};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

pub const QUANTUM: f64 = 4.0;
pub const SET_TEMPO: [f64; 8] = [4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct RawState {
    pub tempo: f64,
    pub beat: f64,
    pub phase: f64,
    pub playing: i32,
}

#[cfg(has_link)]
mod ffi {
    use super::RawState;
    pub enum Raw {}
    extern "C" {
        pub fn bbr_link_create(bpm: f64) -> *mut Raw;
        pub fn bbr_link_destroy(l: *mut Raw);
        pub fn bbr_link_enable(l: *mut Raw, on: i32);
        pub fn bbr_link_enable_start_stop(l: *mut Raw, on: i32);
        pub fn bbr_link_peers(l: *mut Raw) -> u32;
        pub fn bbr_link_now(l: *mut Raw) -> i64;
        pub fn bbr_link_capture(l: *mut Raw, quantum: f64, host_micros: i64, out: *mut RawState);
        pub fn bbr_link_set_tempo(l: *mut Raw, bpm: f64, host_micros: i64);
        pub fn bbr_link_set_playing(l: *mut Raw, playing: i32, host_micros: i64);
    }
}

pub trait Session: Send + Sync {
    fn enable(&self, on: bool);
    fn start_stop(&self, on: bool);
    fn peers(&self) -> u32;
    fn now(&self) -> i64;
    fn capture(&self, host: i64) -> RawState;
    fn set_tempo(&self, bpm: f64, host: i64);
    fn set_playing(&self, playing: bool, host: i64);
}

#[cfg(has_link)]
pub struct Native(*mut ffi::Raw);

#[cfg(has_link)]
unsafe impl Send for Native {}
#[cfg(has_link)]
unsafe impl Sync for Native {}

#[cfg(has_link)]
impl Native {
    pub fn new(bpm: f64) -> Native {
        Native(unsafe { ffi::bbr_link_create(bpm) })
    }
}

#[cfg(has_link)]
impl Drop for Native {
    fn drop(&mut self) {
        unsafe { ffi::bbr_link_destroy(self.0) }
    }
}

#[cfg(has_link)]
impl Session for Native {
    fn enable(&self, on: bool) {
        unsafe { ffi::bbr_link_enable(self.0, on as i32) }
    }
    fn start_stop(&self, on: bool) {
        unsafe { ffi::bbr_link_enable_start_stop(self.0, on as i32) }
    }
    fn peers(&self) -> u32 {
        unsafe { ffi::bbr_link_peers(self.0) }
    }
    fn now(&self) -> i64 {
        unsafe { ffi::bbr_link_now(self.0) }
    }
    fn capture(&self, host: i64) -> RawState {
        let mut s = RawState::default();
        unsafe { ffi::bbr_link_capture(self.0, QUANTUM, host, &mut s) };
        s
    }
    fn set_tempo(&self, bpm: f64, host: i64) {
        unsafe { ffi::bbr_link_set_tempo(self.0, bpm, host) }
    }
    fn set_playing(&self, playing: bool, host: i64) {
        unsafe { ffi::bbr_link_set_playing(self.0, playing as i32, host) }
    }
}

pub fn available() -> bool {
    cfg!(has_link)
}

#[derive(Default)]
struct Track {
    tempo_engine: f64,
    tempo_link: f64,
    engine_playing: bool,
    link_playing: bool,
    initialised: bool,
}

pub struct LinkSync {
    session: Mutex<Option<Box<dyn Session>>>,
    pub enabled: AtomicBool,
    pub start_stop: AtomicBool,
    pub quantize: AtomicBool,
    pending: Mutex<Option<f64>>,
    peers: std::sync::atomic::AtomicU32,
    tempo_bits: AtomicU64,
    phase_bits: AtomicU64,
    track: Mutex<Track>,
}

impl Default for LinkSync {
    fn default() -> Self {
        Self {
            session: Mutex::new(None),
            enabled: AtomicBool::new(false),
            start_stop: AtomicBool::new(false),
            quantize: AtomicBool::new(true),
            pending: Mutex::new(None),
            peers: std::sync::atomic::AtomicU32::new(0),
            tempo_bits: AtomicU64::new(0),
            phase_bits: AtomicU64::new(0),
            track: Mutex::new(Track::default()),
        }
    }
}

pub fn next_start_wait(phase: f64, target: f64, quantum: f64, tempo: f64) -> f64 {
    let ahead = (target - phase).rem_euclid(quantum);
    ahead * 60.0 / tempo.max(1.0)
}

impl LinkSync {
    pub fn install(&self, s: Box<dyn Session>) {
        *self.session.lock().unwrap() = Some(s);
    }

    #[cfg(has_link)]
    pub fn install_native(&self, bpm: f64) {
        self.install(Box::new(Native::new(bpm)));
    }

    pub fn set_enabled(&self, on: bool) -> bool {
        let g = self.session.lock().unwrap();
        let Some(s) = g.as_ref() else { return false };
        s.enable(on);
        s.start_stop(on && self.start_stop.load(Ordering::Relaxed));
        self.enabled.store(on, Ordering::Relaxed);
        *self.track.lock().unwrap() = Track::default();
        *self.pending.lock().unwrap() = None;
        true
    }

    pub fn set_start_stop(&self, on: bool) {
        self.start_stop.store(on, Ordering::Relaxed);
        if let Some(s) = self.session.lock().unwrap().as_ref() {
            s.start_stop(on && self.enabled.load(Ordering::Relaxed));
        }
    }

    pub fn status(&self) -> (bool, u32, f64, f64) {
        (self.enabled.load(Ordering::Relaxed), self.peers.load(Ordering::Relaxed), f64::from_bits(self.tempo_bits.load(Ordering::Relaxed)), f64::from_bits(self.phase_bits.load(Ordering::Relaxed)))
    }

    pub fn arm_start(&self, engine: &Engine) -> bool {
        if !self.enabled.load(Ordering::Relaxed) || !self.quantize.load(Ordering::Relaxed) || self.peers.load(Ordering::Relaxed) == 0 {
            return false;
        }
        *self.pending.lock().unwrap() = Some(engine.beat().rem_euclid(QUANTUM));
        true
    }

    pub fn cancel_start(&self) {
        *self.pending.lock().unwrap() = None;
    }

    pub fn block(&self, engine: &Engine, frames: usize, rate: f64, latency_us: u64) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Ok(g) = self.session.try_lock() else { return };
        let Some(s) = g.as_ref() else { return };
        let host = s.now() + latency_us as i64;
        let st = s.capture(host);
        let peers = s.peers();
        self.peers.store(peers, Ordering::Relaxed);
        self.tempo_bits.store(st.tempo.to_bits(), Ordering::Relaxed);
        self.phase_bits.store(st.phase.to_bits(), Ordering::Relaxed);
        let Ok(mut t) = self.track.try_lock() else { return };
        let tempo = engine.tempo();
        let playing = engine.playing();
        if !t.initialised {
            t.initialised = true;
            if peers > 0 {
                engine.push_raw([SET_TEMPO[0], 0.0, 0.0, 0.0, 0.0, st.tempo, 0.0, 0.0]);
                t.tempo_engine = st.tempo;
            } else {
                s.set_tempo(tempo, host);
                t.tempo_engine = tempo;
            }
            t.tempo_link = st.tempo;
            t.engine_playing = playing;
            t.link_playing = st.playing != 0;
            return;
        }
        if (tempo - t.tempo_engine).abs() > 0.004 {
            s.set_tempo(tempo, host);
            t.tempo_engine = tempo;
            t.tempo_link = tempo;
        } else if (st.tempo - t.tempo_link).abs() > 0.004 {
            engine.push_raw([SET_TEMPO[0], 0.0, 0.0, 0.0, 0.0, st.tempo, 0.0, 0.0]);
            t.tempo_engine = st.tempo as f32 as f64;
            t.tempo_link = st.tempo;
        }
        if self.start_stop.load(Ordering::Relaxed) {
            let remote = st.playing != 0;
            if remote != t.link_playing {
                t.link_playing = remote;
                if remote && !playing {
                    if !self.arm_start(engine) {
                        engine.push(op::PLAY, 0, 0, 0.0);
                    }
                } else if !remote && playing {
                    self.cancel_start();
                    engine.push(op::STOP, 0, 0, 0.0);
                }
            } else if playing != t.engine_playing && playing != remote {
                s.set_playing(playing, host);
                t.link_playing = playing;
            }
        }
        t.engine_playing = playing;
        let mut p = self.pending.lock().unwrap();
        if let Some(target) = *p {
            if playing {
                *p = None;
            } else {
                let wait = next_start_wait(st.phase, target, QUANTUM, st.tempo);
                if wait <= frames as f64 / rate {
                    engine.push(op::PLAY, 0, 0, 0.0);
                    *p = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;
    use std::sync::Arc;

    #[test]
    fn wait_until_the_target_phase_wraps_inside_the_quantum() {
        assert!((next_start_wait(1.0, 0.0, 4.0, 120.0) - 1.5).abs() < 1e-9);
        assert!((next_start_wait(0.0, 0.0, 4.0, 120.0)).abs() < 1e-9);
        assert!((next_start_wait(3.9, 0.0, 4.0, 120.0) - 0.05).abs() < 1e-9);
        assert!((next_start_wait(0.5, 2.0, 4.0, 60.0) - 1.5).abs() < 1e-9);
    }

    struct Fake {
        tempo: Mutex<f64>,
        playing: Mutex<bool>,
        peers: u32,
        phase: Mutex<f64>,
        set_calls: Arc<AtomicI64>,
    }

    impl Session for Fake {
        fn enable(&self, _on: bool) {}
        fn start_stop(&self, _on: bool) {}
        fn peers(&self) -> u32 {
            self.peers
        }
        fn now(&self) -> i64 {
            0
        }
        fn capture(&self, _host: i64) -> RawState {
            RawState { tempo: *self.tempo.lock().unwrap(), beat: 0.0, phase: *self.phase.lock().unwrap(), playing: *self.playing.lock().unwrap() as i32 }
        }
        fn set_tempo(&self, bpm: f64, _host: i64) {
            *self.tempo.lock().unwrap() = bpm;
            self.set_calls.fetch_add(1, Ordering::Relaxed);
        }
        fn set_playing(&self, playing: bool, _host: i64) {
            *self.playing.lock().unwrap() = playing;
        }
    }

    fn rig(peers: u32, link_tempo: f64) -> (std::sync::Arc<Engine>, LinkSync, Arc<Fake>) {
        let e = crate::audio::demo_engine(48000.0);
        let calls = Arc::new(AtomicI64::new(0));
        let fake = Arc::new(Fake { tempo: Mutex::new(link_tempo), playing: Mutex::new(false), peers, phase: Mutex::new(0.0), set_calls: calls });
        let ls = LinkSync::default();
        struct Wrap(Arc<Fake>);
        impl Session for Wrap {
            fn enable(&self, o: bool) {
                self.0.enable(o)
            }
            fn start_stop(&self, o: bool) {
                self.0.start_stop(o)
            }
            fn peers(&self) -> u32 {
                self.0.peers()
            }
            fn now(&self) -> i64 {
                self.0.now()
            }
            fn capture(&self, h: i64) -> RawState {
                self.0.capture(h)
            }
            fn set_tempo(&self, b: f64, h: i64) {
                self.0.set_tempo(b, h)
            }
            fn set_playing(&self, p: bool, h: i64) {
                self.0.set_playing(p, h)
            }
        }
        ls.install(Box::new(Wrap(fake.clone())));
        assert!(ls.set_enabled(true));
        (e, ls, fake)
    }

    fn pump(e: &Engine, ls: &LinkSync, n: usize) {
        let mut l = vec![0.0; 128];
        let mut r = vec![0.0; 128];
        for _ in 0..n {
            ls.block(e, 128, 48000.0, 0);
            e.process_into(128, &mut l, &mut r);
        }
    }

    #[test]
    fn the_engine_adopts_a_peers_tempo_and_follows_changes() {
        let (e, ls, fake) = rig(1, 133.0);
        pump(&e, &ls, 3);
        assert!((e.tempo() - 133.0).abs() < 0.01, "{}", e.tempo());
        *fake.tempo.lock().unwrap() = 150.5;
        pump(&e, &ls, 3);
        assert!((e.tempo() - 150.5).abs() < 0.01, "{}", e.tempo());
    }

    #[test]
    fn a_local_tempo_change_is_proposed_to_the_session() {
        let (e, ls, fake) = rig(1, 120.0);
        pump(&e, &ls, 3);
        e.push_raw([SET_TEMPO[0], 0.0, 0.0, 0.0, 0.0, 170.0, 0.0, 0.0]);
        pump(&e, &ls, 3);
        assert!((*fake.tempo.lock().unwrap() - 170.0).abs() < 0.01);
    }

    #[test]
    fn a_quantized_start_waits_for_the_phase() {
        let (e, ls, fake) = rig(1, 120.0);
        ls.set_start_stop(true);
        pump(&e, &ls, 3);
        *fake.phase.lock().unwrap() = 2.0;
        assert!(ls.arm_start(&e));
        pump(&e, &ls, 3);
        assert!(!e.playing());
        *fake.phase.lock().unwrap() = 3.9995;
        pump(&e, &ls, 3);
        assert!(e.playing());
    }

    #[test]
    fn without_peers_the_start_is_immediate() {
        let (e, ls, _fake) = rig(0, 120.0);
        pump(&e, &ls, 2);
        assert!(!ls.arm_start(&e));
    }

    #[test]
    fn a_remote_start_and_stop_drive_the_engine() {
        let (e, ls, fake) = rig(1, 120.0);
        ls.set_start_stop(true);
        pump(&e, &ls, 3);
        *fake.playing.lock().unwrap() = true;
        *fake.phase.lock().unwrap() = 3.9999;
        pump(&e, &ls, 4);
        assert!(e.playing());
        *fake.playing.lock().unwrap() = false;
        pump(&e, &ls, 3);
        assert!(!e.playing());
    }

    #[test]
    fn pressing_play_locally_tells_the_session() {
        let (e, ls, fake) = rig(1, 120.0);
        ls.set_start_stop(true);
        pump(&e, &ls, 3);
        e.push(op::PLAY, 0, 0, 0.0);
        pump(&e, &ls, 3);
        assert!(*fake.playing.lock().unwrap());
    }
}

#[cfg(all(test, has_link))]
mod native_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn until(f: impl Fn() -> bool, secs: u64) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn two_sessions_find_each_other_and_share_tempo_and_start() {
        let a = Native::new(120.0);
        let b = Native::new(120.0);
        a.start_stop(true);
        b.start_stop(true);
        a.enable(true);
        b.enable(true);
        assert!(until(|| a.peers() >= 1 && b.peers() >= 1, 10), "peers a {} b {}", a.peers(), b.peers());
        a.set_tempo(141.0, a.now());
        assert!(until(|| (b.capture(b.now()).tempo - 141.0).abs() < 0.01, 5), "tempo {}", b.capture(b.now()).tempo);
        a.set_playing(true, a.now() + 100_000);
        assert!(until(|| b.capture(b.now() + 200_000).playing == 1, 5));
        a.enable(false);
        b.enable(false);
    }
}
