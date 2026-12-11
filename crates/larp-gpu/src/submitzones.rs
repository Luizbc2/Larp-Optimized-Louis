//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::time::{Duration, Instant};
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    MipBudget,
    MipGather,
    MipResources,
    MipQueue,
    MipRecord,
    MipSubmit,
    MipPublish,
    MipSlots,
    TextureGather,
    TextureCopies,
    TextureSlots,
    SmallGather,
    SmallRecord,
    SmallFinish,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    static TIMING: RefCell<Option<SlowSubmission>> = const { RefCell::new(None) };
}

struct SlowSubmission {
    start: Instant,
    frame: u64,
    phase: Place,
    phase_start: Instant,
    longest: (Place, Duration),
}

impl SlowSubmission {
    fn new(now: Instant, frame: u64) -> Self {
        Self { start: now, frame, phase: Place::Lock, phase_start: now, longest: (Place::Lock, Duration::ZERO) }
    }

    fn next(&mut self, phase: Place, now: Instant) {
        let elapsed = now - self.phase_start;
        if elapsed > self.longest.1 {
            self.longest = (self.phase, elapsed);
        }
        self.phase = phase;
        self.phase_start = now;
    }

    fn report(mut self, now: Instant) {
        let elapsed = now - self.start;
        if elapsed < Duration::from_millis(25) {
            return;
        }
        self.next(self.phase, now);
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nth = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if nth <= 64 || nth.is_power_of_two() || elapsed >= Duration::from_millis(100) {
            tracing::info!(
                frame = self.frame,
                total_ms = elapsed.as_millis() as u64,
                phase = ?self.longest.0,
                phase_ms = self.longest.1.as_millis() as u64,
                nth,
                "slow GPU submission"
            );
        }
    }
}

/// A nested submission keeps its own timings, then restores the caller's.
struct TimingScope(Option<SlowSubmission>);

impl TimingScope {
    fn start() -> Self {
        let new = SlowSubmission::new(Instant::now(), crate::frame::current());
        Self(TIMING.with(|t| t.replace(Some(new))))
    }
}

impl Drop for TimingScope {
    fn drop(&mut self) {
        let finished = TIMING.with(|t| t.replace(self.0.take()));
        if let Some(finished) = finished {
            finished.report(Instant::now());
        }
    }
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::MipBudget => at!("submit: mip budget"),
        Place::MipGather => at!("submit: collect mip uploads"),
        Place::MipResources => at!("submit: resolve mip textures"),
        Place::MipQueue => at!("submit: mip queue dependencies and allocator"),
        Place::MipRecord => at!("submit: record mip copies"),
        Place::MipSubmit => at!("submit: execute mip copies"),
        Place::MipPublish => at!("submit: publish mip images"),
        Place::MipSlots => at!("submit: remake mip descriptors"),
        Place::TextureGather => at!("submit: texture detiling and waits"),
        Place::TextureCopies => at!("submit: texture copy lists"),
        Place::TextureSlots => at!("submit: texture descriptor updates"),
        Place::SmallGather => at!("submit: collect buffer uploads"),
        Place::SmallRecord => at!("submit: record buffer uploads"),
        Place::SmallFinish => at!("submit: signal uploads and send tile mappings"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    _timing: Option<TimingScope>,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, _timing: None };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, _timing: None }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timing = crate::pipeline::city::enabled().then(TimingScope::start);
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, _timing: timing };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, _timing: timing }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if crate::pipeline::city::enabled() {
        TIMING.with_borrow_mut(|timing| {
            if let Some(timing) = timing {
                timing.next(place, Instant::now());
            }
        });
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}
