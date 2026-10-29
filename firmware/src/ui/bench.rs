//! A scripted scrolling benchmark (M0/S2): synthetic drags on the list, in each render mode, so
//! renderer changes can be compared without someone scrolling by hand.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use slint::LogicalPosition;
use slint::platform::{PointerEventButton, WindowEvent};

use super::platform::RenderMode;

/// A point inside the list (the right-hand column of the spike screen).
const LIST_X: f32 = 560.0;
const DRAG_STEPS: u32 = 45;
const STEP_PX: f32 = 8.0;

pub enum Action {
    SetMode(RenderMode),
    /// Switch the test screen's content (the `variant` property).
    Variant(i32),
    /// Run a setup function for the next measurements, labelled in the log.
    Setup(&'static str, fn()),
    Wait(Duration),
    Event(WindowEvent),
    Start,
    End(&'static str),
}

pub struct Bench {
    actions: VecDeque<Action>,
    waiting_until: Option<Instant>,
    measuring: Option<Measurement>,
    variant: i32,
    label: &'static str,
}

struct Measurement {
    started: Instant,
    frames: u32,
    render: Duration,
    dirty_px: u64,
}

impl Bench {
    /// Runs every (mode, variant, label, setup) entry: two drags each, down and up.
    pub fn new(runs: &[(RenderMode, i32, &'static str, fn())]) -> Self {
        let mut actions = VecDeque::new();
        actions.push_back(Action::Wait(Duration::from_secs(3)));
        for &(mode, variant, label, setup) in runs {
            actions.push_back(Action::Setup(label, setup));
            actions.push_back(Action::SetMode(mode));
            actions.push_back(Action::Variant(variant));
            for round in 0..2 {
                let (from, dy) = if round % 2 == 0 { (440.0, -STEP_PX) } else { (80.0, STEP_PX) };
                let at = |step: u32| LogicalPosition::new(LIST_X, from + dy * step as f32);
                actions.push_back(Action::Wait(Duration::from_millis(1500)));
                actions.push_back(Action::Event(WindowEvent::PointerPressed {
                    position: at(0),
                    button: PointerEventButton::Left,
                }));
                actions.push_back(Action::Start);
                for step in 1..=DRAG_STEPS {
                    actions.push_back(Action::Event(WindowEvent::PointerMoved { position: at(step) }));
                }
                actions.push_back(Action::End("drag"));
                actions.push_back(Action::Event(WindowEvent::PointerReleased {
                    position: at(DRAG_STEPS),
                    button: PointerEventButton::Left,
                }));
                actions.push_back(Action::Event(WindowEvent::PointerExited));
            }
        }
        Self { actions, waiting_until: None, measuring: None, variant: 0, label: "" }
    }

    /// The next scripted step, if one is due. Called once per event-loop iteration.
    pub fn next(&mut self, mode: &mut RenderMode, set_variant: &dyn Fn(i32)) -> Option<WindowEvent> {
        if let Some(until) = self.waiting_until {
            if Instant::now() < until {
                return None;
            }
            self.waiting_until = None;
        }
        loop {
            match self.actions.pop_front()? {
                Action::SetMode(m) => *mode = m,
                Action::Setup(label, setup) => {
                    setup();
                    self.label = label;
                }
                Action::Variant(v) => {
                    set_variant(v);
                    self.variant = v;
                }
                Action::Wait(d) => {
                    self.waiting_until = Some(Instant::now() + d);
                    return None;
                }
                Action::Event(e) => return Some(e),
                Action::Start => {
                    self.measuring = Some(Measurement { started: Instant::now(), frames: 0, render: Duration::ZERO, dirty_px: 0 })
                }
                Action::End(what) => {
                    if let Some(m) = self.measuring.take() {
                        let elapsed = m.started.elapsed();
                        let frames = m.frames.max(1);
                        log::info!(
                            "bench [{}] {mode:?} variant {} {what}: {} frames in {} ms = {:.1} fps, render {:.1} ms/frame, dirty {} kpx/frame",
                            self.label,
                            self.variant,
                            m.frames,
                            elapsed.as_millis(),
                            m.frames as f32 / elapsed.as_secs_f32(),
                            m.render.as_secs_f32() * 1000.0 / frames as f32,
                            m.dirty_px / u64::from(frames) / 1000,
                        );
                    }
                }
            }
        }
    }

    pub fn frame(&mut self, render: Duration, dirty_px: u32) {
        if let Some(m) = &mut self.measuring {
            m.frames += 1;
            m.render += render;
            m.dirty_px += u64::from(dirty_px);
        }
    }

    pub fn done(&self) -> bool {
        self.actions.is_empty() && self.waiting_until.is_none()
    }
}
