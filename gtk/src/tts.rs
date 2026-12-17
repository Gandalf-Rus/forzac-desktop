//! Linux GTK 4 text-to-speech controller (`tts`): background ONNX synthesis + PCM playback worker, on-demand `curl`
//! voice pack download with SHA-256 verification, "Voice ready" pill, and reading-log heartbeats.
//!
//! When stopped or paused, the audio sink closes and the worker thread parks on a condvar (0% idle CPU). TTS never
//! acquires the display-sleep inhibitor so the screen may turn off while listening.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use forzac_core::i18n::{fill, tr};
use forzac_core::tts::{self, PlaybackState, TtsEngine, Utterance, VoicePack};
use forzac_core::{Book, Locator};
use gtk::{gio, glib, prelude::*};
use rodio::{OutputStream, Sink, Source, buffer::SamplesBuffer};

use crate::menu::Menu;
use crate::page_view::PageView;

/// Snapshot of TTS state pushed to the GTK UI (reading menu + page highlight).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiState {
    pub state: PlaybackState,
    pub speed_index: usize,
    pub downloading: bool,
    pub download_pct: u8,
}

const ABORT_DISCARD: u8 = 0;
const ABORT_PAUSE: u8 = 1;
const ABORT_SPEED: u8 = 2;

/// Remaining unplayed audio saved on Pause or mid-sentence speed change so playback continues in ~5 ms from the exact
/// same spot with 0% idle CPU while paused.
struct PausedTail {
    start: Locator,
    end: Locator,
    samples: Vec<f32>,
    sample_rate: u32,
    speed: f32,
}

/// Shared worker coordination between GTK main loop and background synthesis/audio thread.
struct Shared {
    state: Mutex<WorkerState>,
    wake: Condvar,
    /// Bumped on every jump, pause, stop, or step so the audio writer aborts immediately (<10 ms).
    generation: AtomicU64,
    /// Controls what the audio writer saves when aborted (`ABORT_DISCARD`, `ABORT_PAUSE`, or `ABORT_SPEED`).
    abort_mode: AtomicU8,
    /// Unplayed audio tails saved on Pause / speed change (FIFO), drained immediately before touching ONNX.
    paused_queue: Mutex<VecDeque<PausedTail>>,
}

struct WorkerState {
    engine: TtsEngine,
    book: Arc<Book>,
    voices_root: PathBuf,
    quit: bool,
}

/// Events sent from the background worker to the GTK main loop.
enum WorkerEvent {
    Utterance { start: Locator, end: Locator, paused: bool, delay_ms: u64, epoch: u64 },
    Stopped,
    Error(String),
    LogTick,
}

pub struct TtsController {
    shared: Arc<Shared>,
    view: glib::WeakRef<PageView>,
    window: glib::WeakRef<gtk::ApplicationWindow>,
    overlay: glib::WeakRef<gtk::Overlay>,
    menu: Rc<Menu>,
    state: Cell<PlaybackState>,
    speed_index: Cell<usize>,
    downloading: Cell<bool>,
    download_cancel: RefCell<Option<Arc<AtomicBool>>>,
    pill: RefCell<Option<gtk::Button>>,
    on_speed: Rc<dyn Fn(usize)>,
    on_log_tick: Rc<dyn Fn()>,
    /// True while TTS itself is turning/scrolling the page so manual-navigation listener ignores it.
    auto_moving: Cell<bool>,
    /// Span of the utterance currently audible / highlighted (may trail `engine.cursor` which prefetches ahead).
    playing_span: Cell<Option<(Locator, Locator)>>,
    dispatcher_id: usize,
}

thread_local! {
    static DISPATCHERS: RefCell<std::collections::HashMap<usize, Box<dyn Fn()>>> = RefCell::default();
}

static NEXT_DISPATCHER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn dispatch(id: usize) {
    DISPATCHERS.with(|d| {
        if let Some(f) = d.borrow().get(&id) {
            f();
        }
    });
}

fn unregister_dispatcher(id: usize) {
    DISPATCHERS.with(|d| d.borrow_mut().remove(&id));
}

impl TtsController {
    pub fn new(
        window: &gtk::ApplicationWindow,
        overlay: &gtk::Overlay,
        view: &PageView,
        menu: Rc<Menu>,
        initial_speed: usize,
        on_speed: impl Fn(usize) + 'static,
        on_log_tick: impl Fn() + 'static,
    ) -> Rc<Self> {
        let voices_root = glib::user_data_dir().join("forzac").join("voices");
        let shared = Arc::new(Shared {
            state: Mutex::new(WorkerState { engine: TtsEngine::new(initial_speed), book: view.book(), voices_root, quit: false }),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
            abort_mode: AtomicU8::new(ABORT_DISCARD),
            paused_queue: Mutex::new(VecDeque::new()),
        });

        let (tx, rx) = std::sync::mpsc::channel::<WorkerEvent>();
        let worker_shared = Arc::clone(&shared);
        let rx = Rc::new(RefCell::new(rx));
        let dispatcher_id = NEXT_DISPATCHER.fetch_add(1, Ordering::Relaxed);

        let ctrl = Rc::new(Self {
            shared,
            view: view.downgrade(),
            window: window.downgrade(),
            overlay: overlay.downgrade(),
            menu,
            state: Cell::new(PlaybackState::Stopped),
            speed_index: Cell::new(initial_speed),
            downloading: Cell::new(false),
            download_cancel: RefCell::new(None),
            pill: RefCell::new(None),
            on_speed: Rc::new(on_speed),
            on_log_tick: Rc::new(on_log_tick),
            auto_moving: Cell::new(false),
            playing_span: Cell::new(None),
            dispatcher_id,
        });

        // Push-based wakeup on GTK main context: 0 wakeups and 0% CPU while idle or paused.
        let weak = Rc::downgrade(&ctrl);
        let signaled = Arc::new(AtomicBool::new(false));
        let sig_drain = Arc::clone(&signaled);
        DISPATCHERS.with(|d| {
            d.borrow_mut().insert(
                dispatcher_id,
                Box::new(move || {
                    sig_drain.store(false, Ordering::SeqCst);
                    let Some(ctrl) = weak.upgrade() else { return };
                    let rx = rx.borrow();
                    while let Ok(ev) = rx.try_recv() {
                        ctrl.handle_event(ev);
                    }
                }),
            );
        });
        let main_ctx = glib::MainContext::default();
        let notify: Arc<dyn Fn(WorkerEvent) + Send + Sync> = Arc::new(move |ev| {
            let _ = tx.send(ev);
            if !signaled.swap(true, Ordering::SeqCst) {
                main_ctx.invoke(move || dispatch(dispatcher_id));
            }
        });
        thread::Builder::new().name("forzac-tts".into()).spawn(move || worker_loop(worker_shared, notify)).ok();

        ctrl
    }

    pub fn is_active(&self) -> bool {
        self.state.get() != PlaybackState::Stopped
    }

    /// Starts narration from the current page's top visible position, or toggles pause/resume if already active.
    pub fn toggle(self: &Rc<Self>) {
        match self.state.get() {
            PlaybackState::Stopped => {
                let Some(view) = self.view.upgrade() else { return };
                self.start_at(view.locator());
            }
            PlaybackState::Playing => self.set_paused(true),
            PlaybackState::Paused => self.set_paused(false),
        }
    }

    /// Starts (or jumps) narration at `at`. Prompts to download the voice pack if not installed yet.
    pub fn start_at(self: &Rc<Self>, at: Locator) {
        self.dismiss_pill();
        let Some(view) = self.view.upgrade() else { return };
        let book = view.book();
        if book.page_count().is_some() {
            return;
        }
        let lang = tts::book_language(&book);
        let Some(pack) = tts::pack_for(&lang) else {
            self.show_notice(tr("No voice available for this book's language."));
            return;
        };
        let voices_root = self.shared.state.lock().unwrap().voices_root.clone();
        if !tts::is_installed(&voices_root, pack) {
            self.prompt_download(pack);
            return;
        }
        self.begin_playback(at);
    }

    /// Moves TTS to `at` when the user manually turns a page, scrolls, or jumps while TTS is playing.
    pub fn on_manual_move(self: &Rc<Self>, at: Locator) {
        if self.auto_moving.get() || self.state.get() != PlaybackState::Playing {
            return;
        }
        self.begin_playback(at);
    }

    /// Jumps to the previous (`delta < 0`) or next (`delta > 0`) sentence while TTS is active.
    pub fn step_sentence(&self, delta: i32) {
        if !self.is_active() {
            return;
        }
        self.shared.abort_mode.store(ABORT_DISCARD, Ordering::SeqCst);
        self.shared.paused_queue.lock().unwrap().clear();
        let mut st = self.shared.state.lock().unwrap();
        let book = Arc::clone(&st.book);
        let paused = st.engine.state() == PlaybackState::Paused;
        if let Some((start, _)) = self.playing_span.get() {
            let _ = st.engine.start(&book, start);
            if paused {
                st.engine.pause();
            }
        }
        if let Some(u) = st.engine.step(&book, delta).cloned() {
            self.shared.generation.fetch_add(1, Ordering::SeqCst);
            drop(st);
            self.apply_utterance(&u, paused);
            self.shared.wake.notify_all();
        }
    }

    /// Steps speed preset (`0.8×`, `1.0×`, `1.25×`, `1.5×`, `2.0×`) by `delta` and persists it.
    pub fn step_speed(&self, delta: i32) {
        let next = (self.speed_index.get() as i32 + delta).clamp(0, forzac_core::settings::TTS_SPEEDS.len() as i32 - 1) as usize;
        if next == self.speed_index.get() {
            return;
        }
        self.apply_speed(next);
    }

    /// Cycles speed preset forward (for clicking the speed button in the reading menu).
    pub fn cycle_speed(&self) {
        let next = (self.speed_index.get() + 1) % forzac_core::settings::TTS_SPEEDS.len();
        self.apply_speed(next);
    }

    fn apply_speed(&self, next: usize) {
        self.speed_index.set(next);
        match self.state.get() {
            PlaybackState::Playing => {
                // Save only the currently audible tail and time-stretch it in <1 ms via WSOLA so playback continues
                // seamlessly from the exact same word at the new speed; subsequent sentences synthesise natively.
                self.shared.abort_mode.store(ABORT_SPEED, Ordering::SeqCst);
                self.shared.state.lock().unwrap().engine.set_speed_index(next);
                self.shared.generation.fetch_add(1, Ordering::SeqCst);
                self.shared.wake.notify_all();
            }
            PlaybackState::Paused => {
                // Keep only the current paused tail (stretched lazily on Resume) and drop future old-speed chunks.
                let tail_start = {
                    let mut pq = self.shared.paused_queue.lock().unwrap();
                    let first = pq.pop_front();
                    pq.clear();
                    let start = first.as_ref().map(|t| t.start);
                    if let Some(t) = first {
                        pq.push_back(t);
                    }
                    start
                };
                let mut st = self.shared.state.lock().unwrap();
                st.engine.set_speed_index(next);
                let book = Arc::clone(&st.book);
                if let Some(start) = tail_start {
                    if st.engine.start(&book, start) {
                        let _ = st.engine.advance(&book);
                    }
                    st.engine.pause();
                } else if let Some((start, _)) = self.playing_span.get() {
                    let _ = st.engine.start(&book, start);
                    st.engine.pause();
                }
            }
            PlaybackState::Stopped => {
                self.shared.state.lock().unwrap().engine.set_speed_index(next);
            }
        }
        (self.on_speed)(next);
        self.sync_menu();
    }

    /// Stops playback, clears highlight, closes audio sink, and parks worker thread.
    pub fn stop(&self) -> bool {
        if !self.is_active() {
            return false;
        }
        self.state.set(PlaybackState::Stopped);
        self.playing_span.set(None);
        self.shared.abort_mode.store(ABORT_DISCARD, Ordering::SeqCst);
        self.shared.paused_queue.lock().unwrap().clear();
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut st = self.shared.state.lock().unwrap();
            st.engine.stop();
        }
        self.shared.wake.notify_all();
        if let Some(view) = self.view.upgrade() {
            view.set_tts_highlight(None);
        }
        self.sync_menu();
        true
    }

    /// Cancels an active background voice pack download.
    pub fn cancel_download(&self) {
        if let Some(flag) = self.download_cancel.borrow_mut().take() {
            flag.store(true, Ordering::SeqCst);
        }
        self.downloading.set(false);
        self.sync_menu();
    }

    /// Tears down the background worker cleanly when the book window closes.
    pub fn shutdown(&self) {
        self.cancel_download();
        self.stop();
        unregister_dispatcher(self.dispatcher_id);
        {
            let mut st = self.shared.state.lock().unwrap();
            st.quit = true;
        }
        self.shared.wake.notify_all();
    }

    fn set_paused(&self, paused: bool) {
        let next = if paused { PlaybackState::Paused } else { PlaybackState::Playing };
        self.state.set(next);
        self.shared.abort_mode.store(if paused { ABORT_PAUSE } else { ABORT_DISCARD }, Ordering::SeqCst);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut st = self.shared.state.lock().unwrap();
            if paused { st.engine.pause() } else { st.engine.resume() }
        }
        if let Some((start, end)) = self.playing_span.get() {
            self.show_highlight(start, end, paused);
        }
        self.shared.wake.notify_all();
        self.sync_menu();
    }

    fn begin_playback(&self, at: Locator) {
        self.shared.abort_mode.store(ABORT_DISCARD, Ordering::SeqCst);
        self.shared.paused_queue.lock().unwrap().clear();
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        let started = {
            let mut st = self.shared.state.lock().unwrap();
            let book = Arc::clone(&st.book);
            if st.engine.start(&book, at) { st.engine.current().cloned() } else { None }
        };
        if let Some(u) = started {
            self.state.set(PlaybackState::Playing);
            self.apply_utterance(&u, false);
            self.shared.wake.notify_all();
        } else {
            self.state.set(PlaybackState::Stopped);
            self.playing_span.set(None);
            if let Some(view) = self.view.upgrade() {
                view.set_tts_highlight(None);
            }
        }
        self.sync_menu();
    }

    fn handle_event(self: &Rc<Self>, ev: WorkerEvent) {
        match ev {
            WorkerEvent::Utterance { start, end, paused, delay_ms, epoch } => {
                if !self.is_active() || self.shared.generation.load(Ordering::SeqCst) != epoch {
                    return;
                }
                if delay_ms >= 20 {
                    let weak = Rc::downgrade(self);
                    glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
                        let Some(ctrl) = weak.upgrade() else { return };
                        if !ctrl.is_active() || ctrl.shared.generation.load(Ordering::SeqCst) != epoch {
                            return;
                        }
                        ctrl.show_highlight(start, end, paused);
                    });
                } else {
                    self.show_highlight(start, end, paused);
                }
            }
            WorkerEvent::Stopped => {
                self.state.set(PlaybackState::Stopped);
                if let Some(view) = self.view.upgrade() {
                    view.set_tts_highlight(None);
                }
                self.sync_menu();
            }
            WorkerEvent::Error(msg) => {
                self.state.set(PlaybackState::Stopped);
                if let Some(view) = self.view.upgrade() {
                    view.set_tts_highlight(None);
                }
                self.sync_menu();
                self.show_notice(&msg);
            }
            WorkerEvent::LogTick => {
                if self.state.get() == PlaybackState::Playing {
                    (self.on_log_tick)();
                }
            }
        }
    }

    fn show_highlight(&self, start: Locator, end: Locator, paused: bool) {
        self.playing_span.set(Some((start, end)));
        if let Some(view) = self.view.upgrade() {
            self.auto_moving.set(true);
            view.show_tts_locator(start);
            view.set_tts_highlight(Some((start, end, paused)));
            self.auto_moving.set(false);
        }
    }

    fn apply_utterance(&self, u: &Utterance, paused: bool) {
        self.show_highlight(u.start, u.end, paused);
    }

    fn sync_menu(&self) {
        self.menu.set_tts_state(UiState {
            state: self.state.get(),
            speed_index: self.speed_index.get(),
            downloading: self.downloading.get(),
            download_pct: 0,
        });
    }

    /// Compact confirmation dialog; clicking Download closes immediately and fetches in the background.
    fn prompt_download(self: &Rc<Self>, pack: &'static VoicePack) {
        if self.downloading.get() {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        let voice = tts::voices::voice_label(pack);
        let msg = fill(tr("Download {voice} (~{mb} MB)?"), &[("voice", voice), ("mb", &pack.size_mb.to_string())]);
        let dialog = gtk::AlertDialog::builder()
            .message(&msg)
            .buttons([tr("Cancel"), tr("Download")])
            .cancel_button(0)
            .default_button(1)
            .modal(true)
            .build();
        let ctrl = Rc::clone(self);
        dialog.choose(Some(&window), gio::Cancellable::NONE, move |choice| {
            if choice == Ok(1) {
                ctrl.start_download(pack);
            }
        });
    }

    fn start_download(self: &Rc<Self>, pack: &'static VoicePack) {
        let cancel = Arc::new(AtomicBool::new(false));
        *self.download_cancel.borrow_mut() = Some(Arc::clone(&cancel));
        self.downloading.set(true);
        let voice_label = tts::voices::voice_label(pack);
        self.menu.set_tts_download_label(&fill(tr("Downloading {voice}…"), &[("voice", voice_label)]));
        self.sync_menu();

        let voices_root = self.shared.state.lock().unwrap().voices_root.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        thread::spawn(move || {
            let res = download_and_unpack(pack, &voices_root, &cancel);
            let _ = tx.send(res);
        });

        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(120), move || {
            let Some(ctrl) = weak.upgrade() else { return glib::ControlFlow::Break };
            match rx.try_recv() {
                Ok(Ok(())) => {
                    ctrl.downloading.set(false);
                    ctrl.download_cancel.borrow_mut().take();
                    ctrl.sync_menu();
                    ctrl.show_ready_pill(pack);
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    let was_cancelled = ctrl.download_cancel.borrow_mut().take().is_some_and(|c| c.load(Ordering::SeqCst));
                    ctrl.downloading.set(false);
                    ctrl.sync_menu();
                    if !was_cancelled {
                        eprintln!("tts voice download failed: {err}");
                        ctrl.show_notice(tr("Couldn't download voice pack."));
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    ctrl.downloading.set(false);
                    ctrl.sync_menu();
                    glib::ControlFlow::Break
                }
            }
        });
    }

    /// Shows an unobtrusive pill at the bottom of the page (matching the `← Back` pill) when a voice pack is ready.
    fn show_ready_pill(self: &Rc<Self>, pack: &'static VoicePack) {
        self.dismiss_pill();
        let Some(overlay) = self.overlay.upgrade() else { return };
        let voice = tts::voices::voice_label(pack);
        let label = fill(tr("{voice} ready · Press r"), &[("voice", voice)]);
        let pill = gtk::Button::with_label(&label);
        pill.add_css_class("tts-pill");
        pill.set_halign(gtk::Align::Center);
        pill.set_valign(gtk::Align::End);
        pill.set_margin_bottom(148);
        pill.set_focusable(false);
        let ctrl = Rc::downgrade(self);
        pill.connect_clicked(move |_| {
            if let Some(c) = ctrl.upgrade() {
                c.dismiss_pill();
                c.toggle();
            }
        });
        overlay.add_overlay(&pill);
        *self.pill.borrow_mut() = Some(pill);

        // Auto-hide after 8 seconds if the reader keeps reading by eye.
        let ctrl = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_secs(8), move || {
            if let Some(c) = ctrl.upgrade() {
                c.dismiss_pill();
            }
        });
    }

    fn dismiss_pill(&self) {
        if let Some(pill) = self.pill.borrow_mut().take()
            && let Some(overlay) = self.overlay.upgrade()
            && pill.parent().is_some()
        {
            overlay.remove_overlay(&pill);
        }
    }

    fn show_notice(&self, message: &str) {
        let Some(window) = self.window.upgrade() else { return };
        gtk::AlertDialog::builder().message(message).buttons([tr("Close")]).cancel_button(0).default_button(0).modal(true).build().choose(
            Some(&window),
            gio::Cancellable::NONE,
            |_| {},
        );
    }
}

fn download_and_unpack(pack: &VoicePack, voices_root: &std::path::Path, cancel: &AtomicBool) -> Result<(), String> {
    if pack.files.is_empty() {
        return Err(format!("no download URL configured yet for {}", pack.id));
    }
    let dest = tts::pack_dir(voices_root, pack.lang);
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    for file in pack.files {
        let tmp = dest.join(format!(".{}.part", file.name));
        let final_path = dest.join(file.name);
        let mut child = Command::new("curl")
            .args(["-fsSL", "--output"])
            .arg(&tmp)
            .arg(file.url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl: {e}"))?;

        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&tmp);
                return Err("cancelled".to_owned());
            }
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) if status.success() => break,
                Some(status) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("curl exited with {status} for {}", file.name));
                }
                None => thread::sleep(Duration::from_millis(80)),
            }
        }

        if !file.sha256.is_empty() && !tts::verify_sha256(&tmp, file.sha256).map_err(|e| e.to_string())? {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("SHA-256 mismatch for {}", file.name));
        }
        std::fs::rename(&tmp, &final_path).map_err(|e| e.to_string())?;
    }
    if !tts::is_installed(voices_root, pack) {
        return Err("downloaded pack is missing required voice files".to_owned());
    }
    Ok(())
}

/// Background worker: parks with 0% CPU when stopped/paused, opens one persistent `rodio::Sink` while playing so
/// consecutive sentences play gaplessly (0 ms stitch), and fires highlight updates on the exact first sample of each
/// utterance via [`NotifyOnStart`].
fn worker_loop(shared: Arc<Shared>, send: Arc<dyn Fn(WorkerEvent) + Send + Sync>) {
    // Lower scheduling priority so synthesis never causes dropped compositor frames at 120 Hz.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::nice(10);
    }

    let mut backend: Option<(String, Box<dyn tts::TtsBackend>)> = None;
    let mut audio_out: Option<AudioOut> = None;
    let mut sink_epoch = u64::MAX;
    let mut last_log = Instant::now();

    loop {
        let (epoch, book, voices_root) = {
            let mut st = shared.state.lock().unwrap();
            while !st.quit && st.engine.state() != PlaybackState::Playing {
                // Drop audio stream outside the state lock when paused/stopped so idle CPU is strictly 0%
                // and any paused audio tail is saved cleanly without lock contention.
                if audio_out.is_some() {
                    drop(st);
                    audio_out = None;
                    st = shared.state.lock().unwrap();
                    continue;
                }
                st = shared.wake.wait(st).unwrap();
            }
            if st.quit {
                return;
            }
            (shared.generation.load(Ordering::SeqCst), Arc::clone(&st.book), st.voices_root.clone())
        };

        // Reset sink immediately on jump, pause/resume, or speed change (<1 ms cancel).
        if sink_epoch != epoch {
            audio_out = None;
            sink_epoch = epoch;
            if shared.abort_mode.swap(ABORT_DISCARD, Ordering::SeqCst) == ABORT_SPEED {
                let tail_start = shared.paused_queue.lock().unwrap().front().map(|t| t.start);
                if let Some(start) = tail_start {
                    let mut st = shared.state.lock().unwrap();
                    if st.engine.state() == PlaybackState::Playing && st.engine.start(&book, start) {
                        let _ = st.engine.advance(&book);
                    }
                }
            }
        }

        // Wait if 4 chunks are already queued in the audio sink (1 playing + 3 ready ahead) so a sequence of short
        // sentences before a long sentence never starves while ONNX synthesises. Uses condvar wait so pause/speed/stop
        // wakes in <1 ms instead of sleeping.
        if let Some(ref out) = audio_out
            && out.queued_len() >= 4
        {
            let st = shared.state.lock().unwrap();
            if !st.quit && st.engine.state() == PlaybackState::Playing && shared.generation.load(Ordering::SeqCst) == epoch {
                let _ = shared.wake.wait_timeout(st, Duration::from_millis(25)).unwrap();
            }
            if last_log.elapsed() >= Duration::from_secs(15) {
                last_log = Instant::now();
                send(WorkerEvent::LogTick);
            }
            continue;
        }

        // Instant Resume / Speed-change continuation: drain any saved tail before touching ONNX (~5 ms start).
        if let Some(mut tail) = shared.paused_queue.lock().unwrap().pop_front() {
            if shared.generation.load(Ordering::SeqCst) != epoch {
                continue;
            }
            let cur_speed = shared.state.lock().unwrap().engine.speed();
            if (tail.speed - cur_speed).abs() >= 0.01 {
                tail.samples = tts::time_stretch_wsola(&tail.samples, tail.sample_rate, cur_speed / tail.speed);
                apply_fade_in(&mut tail.samples, tail.sample_rate, 8);
                tail.speed = cur_speed;
            }
            if audio_out.as_ref().is_some_and(|out| !out.accepts_rate(tail.sample_rate)) {
                audio_out = None;
            }
            if audio_out.is_none() {
                match AudioOut::open(tail.sample_rate, epoch, &shared) {
                    Ok(out) => audio_out = Some(out),
                    Err(e) => {
                        shared.state.lock().unwrap().engine.stop();
                        send(WorkerEvent::Error(format!("Audio device error: {e}")));
                        continue;
                    }
                }
            }
            if let Some(ref out) = audio_out {
                let send_hl = Arc::clone(&send);
                let (start, end) = (tail.start, tail.end);
                out.push(
                    start,
                    end,
                    tail.samples,
                    tail.sample_rate,
                    tail.speed,
                    Box::new(move |delay_ms| {
                        send_hl(WorkerEvent::Utterance { start, end, paused: false, delay_ms, epoch });
                    }),
                );
            }
            continue;
        }

        let lang = tts::book_language(&book);
        let need_open = backend.as_ref().is_none_or(|(l, _)| l != &lang);
        if need_open {
            backend = None;
            let Some(pack) = tts::pack_for(&lang) else {
                send(WorkerEvent::Error(tr("No voice available for this book's language.").to_owned()));
                shared.state.lock().unwrap().engine.stop();
                continue;
            };
            let dir = tts::pack_dir(&voices_root, pack.lang);
            // Keep ONNX to 2 threads (with spinning disabled) so fans stay quiet and UI animations stay smooth.
            match tts::open_backend(pack, &dir, None, 2) {
                Ok(b) => backend = Some((lang.clone(), b)),
                Err(e) => {
                    send(WorkerEvent::Error(e.to_string()));
                    shared.state.lock().unwrap().engine.stop();
                    continue;
                }
            }
        }

        let Some((_, ref mut active_backend)) = backend else { continue };

        // Take current work under lock, then synthesise completely unlocked so the UI never freezes.
        let work = {
            let mut st = shared.state.lock().unwrap();
            if st.engine.state() != PlaybackState::Playing || shared.generation.load(Ordering::SeqCst) != epoch {
                continue;
            }
            st.engine.take_current_work(&book)
        };

        let chunk = match work {
            Some(Ok(c)) => c,
            Some(Err((utterance, speed))) => match active_backend.synthesize(&utterance.text, speed) {
                Ok(audio) => tts::SynthesisedChunk { utterance, audio },
                Err(e) => {
                    shared.state.lock().unwrap().engine.stop();
                    send(WorkerEvent::Error(e.to_string()));
                    continue;
                }
            },
            None => {
                // End of book reached: wait for the last queued utterance to finish playing before stopping.
                if let Some(ref out) = audio_out {
                    while !out.is_empty() && shared.generation.load(Ordering::SeqCst) == epoch {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                if shared.generation.load(Ordering::SeqCst) == epoch {
                    audio_out = None;
                    shared.state.lock().unwrap().engine.stop();
                    send(WorkerEvent::Stopped);
                }
                continue;
            }
        };

        if shared.generation.load(Ordering::SeqCst) != epoch {
            continue;
        }

        // Advance engine cursor now so we know whether the next utterance starts a new paragraph, dialogue turn, or
        // chapter, and so the next loop iteration can synthesise ahead while this chunk plays.
        let (next_info, speed) = {
            let mut st = shared.state.lock().unwrap();
            let speed = st.engine.speed();
            let next_info = if st.engine.state() == PlaybackState::Playing && shared.generation.load(Ordering::SeqCst) == epoch {
                st.engine.advance(&book).map(|u| (u.start, is_dialogue_line(&u.text)))
            } else {
                None
            };
            (next_info, speed)
        };

        let pause_ms = trailing_pause_ms(&chunk.utterance, next_info, speed);
        let trimmed = trim_and_pad(&chunk.audio.samples, chunk.audio.sample_rate, pause_ms);
        if trimmed.is_empty() || chunk.audio.sample_rate == 0 {
            continue;
        }

        if audio_out.as_ref().is_some_and(|out| !out.accepts_rate(chunk.audio.sample_rate)) {
            audio_out = None;
        }
        if audio_out.is_none() {
            match AudioOut::open(chunk.audio.sample_rate, epoch, &shared) {
                Ok(out) => audio_out = Some(out),
                Err(e) => {
                    shared.state.lock().unwrap().engine.stop();
                    send(WorkerEvent::Error(format!("Audio device error: {e}")));
                    continue;
                }
            }
        }

        if let Some(ref out) = audio_out {
            let send_hl = Arc::clone(&send);
            let (start, end) = (chunk.utterance.start, chunk.utterance.end);
            out.push(
                start,
                end,
                trimmed,
                chunk.audio.sample_rate,
                speed,
                Box::new(move |delay_ms| {
                    send_hl(WorkerEvent::Utterance { start, end, paused: false, delay_ms, epoch });
                }),
            );
        }

        if last_log.elapsed() >= Duration::from_secs(15) {
            last_log = Instant::now();
            send(WorkerEvent::LogTick);
        }
    }
}

/// Persistent native audio output stream: prefers in-process `libpulse-simple.so.0` (PipeWire-Pulse, PulseAudio,
/// WSLg) for zero-subprocess streaming with exact server latency reporting and instant `<1 ms` flush, and falls back
/// to `rodio` (ALSA) when PulseAudio/PipeWire is unavailable.
enum AudioOut {
    Pulse(PulseSimpleOut),
    Rodio { _stream: OutputStream, sink: Sink },
}

impl AudioOut {
    fn open(sample_rate: u32, epoch: u64, shared: &Arc<Shared>) -> Result<Self, String> {
        match PulseSimpleOut::open(sample_rate, epoch, shared) {
            Ok(out) => Ok(AudioOut::Pulse(out)),
            Err(pulse_err) => OutputStream::try_default()
                .and_then(|(s, h)| {
                    Sink::try_new(&h).map(|sink| AudioOut::Rodio { _stream: s, sink }).map_err(|_| rodio::StreamError::NoDevice)
                })
                .map_err(|rodio_err| format!("{pulse_err}; {rodio_err}")),
        }
    }

    fn accepts_rate(&self, sample_rate: u32) -> bool {
        match self {
            AudioOut::Pulse(p) => p.sample_rate == sample_rate,
            AudioOut::Rodio { .. } => true,
        }
    }

    fn queued_len(&self) -> usize {
        match self {
            AudioOut::Pulse(p) => p.queued.load(Ordering::SeqCst),
            AudioOut::Rodio { sink, .. } => sink.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.queued_len() == 0
    }

    fn push(&self, start: Locator, end: Locator, samples: Vec<f32>, sample_rate: u32, speed: f32, on_start: Box<dyn FnOnce(u64) + Send>) {
        match self {
            AudioOut::Pulse(p) => {
                p.queued.fetch_add(1, Ordering::SeqCst);
                if p.tx.as_ref().is_none_or(|tx| tx.send((start, end, samples, speed, on_start)).is_err()) {
                    p.queued.fetch_sub(1, Ordering::SeqCst);
                }
            }
            AudioOut::Rodio { sink, .. } => {
                sink.append(NotifyOnStart::new(SamplesBuffer::new(1, sample_rate, samples), move || on_start(0)));
            }
        }
    }
}

type PulseItem = (Locator, Locator, Vec<f32>, f32, Box<dyn FnOnce(u64) + Send>);

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

const PA_STREAM_PLAYBACK: c_int = 1;
const PA_SAMPLE_FLOAT32LE: c_int = 5;

type PaSimpleNewFn = unsafe extern "C" fn(
    server: *const c_char,
    name: *const c_char,
    dir: c_int,
    dev: *const c_char,
    stream_name: *const c_char,
    ss: *const PaSampleSpec,
    map: *const c_void,
    attr: *const c_void,
    error: *mut c_int,
) -> *mut c_void;
type PaSimpleWriteFn = unsafe extern "C" fn(s: *mut c_void, data: *const c_void, bytes: usize, error: *mut c_int) -> c_int;
type PaSimpleOpFn = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> c_int;
type PaSimpleLatencyFn = unsafe extern "C" fn(s: *mut c_void, error: *mut c_int) -> u64;
type PaSimpleFreeFn = unsafe extern "C" fn(s: *mut c_void);

#[derive(Clone, Copy)]
struct PulseApi {
    pa_simple_new: PaSimpleNewFn,
    pa_simple_write: PaSimpleWriteFn,
    pa_simple_drain: PaSimpleOpFn,
    pa_simple_flush: PaSimpleOpFn,
    pa_simple_get_latency: PaSimpleLatencyFn,
    pa_simple_free: PaSimpleFreeFn,
}

// SAFETY: `PulseApi` holds only immutable function pointers loaded from `libpulse-simple.so.0` (kept resident).
unsafe impl Send for PulseApi {}
unsafe impl Sync for PulseApi {}

fn load_pulse_api() -> Option<PulseApi> {
    use std::sync::OnceLock;
    static API: OnceLock<Option<PulseApi>> = OnceLock::new();
    *API.get_or_init(|| unsafe {
        let handle = libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return None;
        }
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let p = libc::dlsym(handle, $name.as_ptr());
                if p.is_null() {
                    return None;
                }
                std::mem::transmute::<*mut c_void, $ty>(p)
            }};
        }
        Some(PulseApi {
            pa_simple_new: sym!(c"pa_simple_new", PaSimpleNewFn),
            pa_simple_write: sym!(c"pa_simple_write", PaSimpleWriteFn),
            pa_simple_drain: sym!(c"pa_simple_drain", PaSimpleOpFn),
            pa_simple_flush: sym!(c"pa_simple_flush", PaSimpleOpFn),
            pa_simple_get_latency: sym!(c"pa_simple_get_latency", PaSimpleLatencyFn),
            pa_simple_free: sym!(c"pa_simple_free", PaSimpleFreeFn),
        })
    })
}

struct PulseHandle(*mut c_void);
// SAFETY: A `pa_simple` handle is moved once into the dedicated audio writer thread and never shared concurrently.
unsafe impl Send for PulseHandle {}

struct PulseSimpleOut {
    sample_rate: u32,
    tx: Option<std::sync::mpsc::Sender<PulseItem>>,
    queued: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PulseSimpleOut {
    fn open(sample_rate: u32, epoch: u64, shared: &Arc<Shared>) -> Result<Self, String> {
        let api = load_pulse_api().ok_or_else(|| "libpulse-simple.so.0 unavailable".to_owned())?;
        let app_name = CString::new("Forzac").unwrap();
        let stream_name = CString::new("Read aloud").unwrap();
        let ss = PaSampleSpec { format: PA_SAMPLE_FLOAT32LE, rate: sample_rate, channels: 1 };
        let mut err: c_int = 0;
        let raw = unsafe {
            (api.pa_simple_new)(
                std::ptr::null(),
                app_name.as_ptr(),
                PA_STREAM_PLAYBACK,
                std::ptr::null(),
                stream_name.as_ptr(),
                &ss,
                std::ptr::null(),
                std::ptr::null(),
                &mut err,
            )
        };
        if raw.is_null() {
            return Err(format!("pa_simple_new failed (code {err})"));
        }
        let handle = PulseHandle(raw);

        let (tx, rx) = std::sync::mpsc::channel::<PulseItem>();
        let queued = Arc::new(AtomicUsize::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));

        let q = Arc::clone(&queued);
        let c = Arc::clone(&cancelled);
        let shared_ref = Arc::clone(shared);

        let thread = thread::Builder::new()
            .name("forzac-pulse".into())
            .spawn(move || {
                let handle = handle;
                let mut err: c_int = 0;
                let mut aborted = false;
                while let Ok((start, end, samples, item_speed, on_start)) = rx.recv() {
                    if c.load(Ordering::SeqCst) || shared_ref.generation.load(Ordering::SeqCst) != epoch {
                        let mode = shared_ref.abort_mode.load(Ordering::SeqCst);
                        if mode == ABORT_PAUSE || mode == ABORT_SPEED {
                            let mut pq = shared_ref.paused_queue.lock().unwrap();
                            if mode == ABORT_SPEED {
                                pq.clear();
                            }
                            pq.push_back(PausedTail { start, end, samples, sample_rate, speed: item_speed });
                            if mode == ABORT_PAUSE {
                                while let Ok((s, e, buf, sp, _)) = rx.try_recv() {
                                    q.fetch_sub(1, Ordering::SeqCst);
                                    pq.push_back(PausedTail { start: s, end: e, samples: buf, sample_rate, speed: sp });
                                }
                            }
                        }
                        q.fetch_sub(1, Ordering::SeqCst);
                        aborted = true;
                        break;
                    }
                    let latency_us = unsafe { (api.pa_simple_get_latency)(handle.0, &mut err) };
                    let delay_ms = if latency_us == u64::MAX { 0 } else { (latency_us / 1000).min(1500) };
                    on_start(delay_ms);

                    let mut written = 0usize;
                    for chunk in samples.chunks(1024) {
                        if c.load(Ordering::SeqCst) || shared_ref.generation.load(Ordering::SeqCst) != epoch {
                            aborted = true;
                            break;
                        }
                        let rc = unsafe { (api.pa_simple_write)(handle.0, chunk.as_ptr().cast(), std::mem::size_of_val(chunk), &mut err) };
                        if rc < 0 {
                            aborted = true;
                            break;
                        }
                        written += chunk.len();
                    }
                    q.fetch_sub(1, Ordering::SeqCst);
                    if aborted {
                        let mode = shared_ref.abort_mode.load(Ordering::SeqCst);
                        if mode == ABORT_PAUSE || mode == ABORT_SPEED {
                            let lat_us = unsafe { (api.pa_simple_get_latency)(handle.0, &mut err) };
                            let lat_samples = if lat_us == u64::MAX {
                                0
                            } else {
                                ((lat_us.min(2_000_000) as usize) * (sample_rate as usize)) / 1_000_000
                            };
                            let rewind_ms = if mode == ABORT_SPEED { 80 } else { 150 };
                            let rewind = (sample_rate as usize * rewind_ms) / 1000;
                            let resume_at = written.saturating_sub(lat_samples).saturating_sub(rewind).min(samples.len());
                            let mut pq = shared_ref.paused_queue.lock().unwrap();
                            if mode == ABORT_SPEED {
                                pq.clear();
                            }
                            if resume_at < samples.len() {
                                let mut tail = samples[resume_at..].to_vec();
                                apply_fade_in(&mut tail, sample_rate, 10);
                                pq.push_back(PausedTail { start, end, samples: tail, sample_rate, speed: item_speed });
                            }
                            if mode == ABORT_PAUSE {
                                while let Ok((s, e, buf, sp, _)) = rx.try_recv() {
                                    q.fetch_sub(1, Ordering::SeqCst);
                                    pq.push_back(PausedTail { start: s, end: e, samples: buf, sample_rate, speed: sp });
                                }
                            }
                        }
                        break;
                    }
                }
                unsafe {
                    if aborted || c.load(Ordering::SeqCst) || shared_ref.generation.load(Ordering::SeqCst) != epoch {
                        (api.pa_simple_flush)(handle.0, &mut err);
                    } else {
                        (api.pa_simple_drain)(handle.0, &mut err);
                    }
                    (api.pa_simple_free)(handle.0);
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self { sample_rate, tx: Some(tx), queued, cancelled, thread: Some(thread) })
    }
}

impl Drop for PulseSimpleOut {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.tx.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn apply_fade_in(samples: &mut [f32], sample_rate: u32, fade_ms: usize) {
    let fade = ((sample_rate as usize * fade_ms) / 1000).min(samples.len());
    for (i, s) in samples.iter_mut().take(fade).enumerate() {
        *s *= i as f32 / fade as f32;
    }
}

fn is_dialogue_line(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with(['—', '–', '"', '“', '‘', '«', '„']) || t.starts_with("- ")
}

/// Deterministic inter-utterance pause in milliseconds, scaled gently by playback speed.
fn trailing_pause_ms(cur: &Utterance, next_info: Option<(Locator, bool)>, speed: f32) -> u32 {
    let base_ms: f32 = match next_info {
        None => 120.0,
        Some((next, _)) if next.chapter != cur.end.chapter => 1500.0,
        Some((next, next_is_dialogue)) if next.block != cur.end.block => {
            if next_is_dialogue {
                580.0
            } else {
                880.0
            }
        }
        Some(_) => {
            let trimmed = cur.text.trim_end_matches(['"', '\'', '”', '’', '»', ')', ']']);
            if trimmed.ends_with(['.', '!', '?', '…']) { 430.0 } else { 190.0 }
        }
    };
    (base_ms / speed.max(0.5).sqrt()).round() as u32
}

/// Trims variable model silence using 10 ms windowed RMS energy (ignoring stray breaths/clicks), applies smooth edge
/// fades, and appends a deterministic silence pad so sentence and paragraph pauses stay consistent.
fn trim_and_pad(samples: &[f32], sample_rate: u32, pause_ms: u32) -> Vec<f32> {
    if samples.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    let win = (sample_rate as usize / 100).max(1); // 10 ms window
    let rms_sq_threshold = 0.012f32 * 0.012f32;
    let is_speech = |w: &[f32]| w.iter().map(|&s| s * s).sum::<f32>() / (w.len() as f32) > rms_sq_threshold;
    let first_win = samples.chunks(win).position(is_speech).unwrap_or(0);
    let last_win = samples.chunks(win).rposition(is_speech).unwrap_or(0);

    let lead = (sample_rate as usize * 15) / 1000;
    let tail = (sample_rate as usize * 20) / 1000;
    let first = (first_win * win).saturating_sub(lead);
    let last = ((last_win + 1) * win + tail).min(samples.len());
    let trimmed = &samples[first..last.max(first)];

    let fade_in = ((sample_rate as usize * 8) / 1000).min(trimmed.len() / 2);
    let fade_out = ((sample_rate as usize * 10) / 1000).min(trimmed.len() / 2);
    let pad = (sample_rate as usize * pause_ms as usize) / 1000;

    let mut out = Vec::with_capacity(trimmed.len() + pad);
    for (i, &s) in trimmed.iter().enumerate() {
        let gain = if fade_in > 0 && i < fade_in {
            i as f32 / fade_in as f32
        } else if fade_out > 0 && i + fade_out >= trimmed.len() {
            (trimmed.len() - 1 - i) as f32 / fade_out as f32
        } else {
            1.0
        };
        out.push((s * gain).clamp(-1.0, 1.0));
    }
    out.resize(out.len() + pad, 0.0);
    out
}

/// Wraps a `rodio::Source` to fire `on_start` on the exact first sample pulled by the audio device.
struct NotifyOnStart<S, F> {
    inner: S,
    on_start: Option<F>,
}

impl<S, F> NotifyOnStart<S, F> {
    fn new(inner: S, on_start: F) -> Self {
        Self { inner, on_start: Some(on_start) }
    }
}

impl<S, F> Iterator for NotifyOnStart<S, F>
where
    S: Source<Item = f32>,
    F: FnOnce(),
{
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some(f) = self.on_start.take() {
            f();
        }
        self.inner.next()
    }
}

impl<S, F> Source for NotifyOnStart<S, F>
where
    S: Source<Item = f32>,
    F: FnOnce(),
{
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
}
