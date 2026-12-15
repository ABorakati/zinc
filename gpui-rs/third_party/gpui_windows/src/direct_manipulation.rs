use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui::*;
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::*,
    Graphics::{DirectManipulation::*, Gdi::*},
    System::Com::*,
    UI::{Input::Pointer::*, WindowsAndMessaging::*},
};

use crate::*;

/// Default viewport size in pixels. The actual content size doesn't matter
/// because we're using the viewport only for gesture recognition, not for
/// visual output.
const DEFAULT_VIEWPORT_SIZE: i32 = 1000;

/// Grace window after `DM_POINTERHITTEST` (`SetContact`) during which VSync keeps polling
/// `Update(None)` even while the viewport status is still `READY` (e.g. two fingers resting
/// briefly on the touchpad before crossing the pan threshold, or another repaint consuming the
/// first frame). Cleared immediately once the gesture enters `RUNNING` or finishes in `READY`.
const CONTACT_POLL_WINDOW: Duration = Duration::from_millis(600);

/// Bounded safety window to flush the `ZoomToRect` identity reset under `MANUALUPDATE` so the
/// next touchpad contact never collides with an unflushed reset, without ever spinning forever.
const RESET_FLUSH_POLL_WINDOW: Duration = Duration::from_millis(250);

/// Pure polling/reset coordination state shared by [`DirectManipulationHandler`] and
/// [`DirectManipulationEventHandler`], factored so state transitions are unit-testable without COM.
#[derive(Default)]
struct PollingState {
    active: Cell<bool>,
    pending_contact_until: Cell<Option<Instant>>,
    resetting_viewport: Cell<bool>,
    reset_flush_until: Cell<Option<Instant>>,
}

impl PollingState {
    fn on_contact_registered(&self, now: Instant) {
        self.pending_contact_until
            .set(Some(now + CONTACT_POLL_WINDOW));
    }

    fn on_reset_started(&self, now: Instant) {
        self.resetting_viewport.set(true);
        self.reset_flush_until
            .set(Some(now + RESET_FLUSH_POLL_WINDOW));
    }

    fn on_reset_finished(&self) {
        self.resetting_viewport.set(false);
        self.reset_flush_until.set(None);
        self.active.set(false);
    }

    fn on_status_running(&self) {
        self.active.set(true);
        self.pending_contact_until.set(None);
    }

    fn on_status_inertia(&self) {
        self.active.set(true);
        self.pending_contact_until.set(None);
    }

    fn on_status_ready(&self) {
        self.active.set(false);
        self.pending_contact_until.set(None);
    }

    fn cancel_all(&self) {
        self.active.set(false);
        self.pending_contact_until.set(None);
        self.resetting_viewport.set(false);
        self.reset_flush_until.set(None);
    }

    fn needs_polling_at(&self, now: Instant, viewport_busy: bool) -> bool {
        if self.active.get() || viewport_busy {
            return true;
        }
        if let Some(until) = self.pending_contact_until.get() {
            if now < until {
                return true;
            }
            self.pending_contact_until.set(None);
        }
        if let Some(until) = self.reset_flush_until.get() {
            if now < until {
                return true;
            }
            self.reset_flush_until.set(None);
            self.resetting_viewport.set(false);
        }
        false
    }
}

pub(crate) struct DirectManipulationHandler {
    manager: IDirectManipulationManager,
    update_manager: IDirectManipulationUpdateManager,
    viewport: IDirectManipulationViewport,
    _handler_cookie: u32,
    window: HWND,
    scale_factor: Rc<Cell<f32>>,
    pending_events: Rc<RefCell<Vec<PlatformInput>>>,
    polling: Rc<PollingState>,
}

impl DirectManipulationHandler {
    pub fn new(window: HWND, scale_factor: f32) -> Result<Self> {
        unsafe {
            let manager: IDirectManipulationManager =
                CoCreateInstance(&DirectManipulationManager, None, CLSCTX_INPROC_SERVER)?;

            let update_manager: IDirectManipulationUpdateManager = manager.GetUpdateManager()?;

            let viewport: IDirectManipulationViewport = manager.CreateViewport(None, window)?;

            let configuration = DIRECTMANIPULATION_CONFIGURATION_INTERACTION
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA
                | DIRECTMANIPULATION_CONFIGURATION_RAILS_X
                | DIRECTMANIPULATION_CONFIGURATION_RAILS_Y
                | DIRECTMANIPULATION_CONFIGURATION_SCALING;
            viewport.ActivateConfiguration(configuration)?;

            viewport.SetViewportOptions(
                DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE
                    | DIRECTMANIPULATION_VIEWPORT_OPTIONS_DISABLEPIXELSNAPPING,
            )?;

            let mut rect = RECT {
                left: 0,
                top: 0,
                right: DEFAULT_VIEWPORT_SIZE,
                bottom: DEFAULT_VIEWPORT_SIZE,
            };
            viewport.SetViewportRect(&mut rect)?;

            manager.Activate(window)?;
            viewport.Enable()?;

            let scale_factor = Rc::new(Cell::new(scale_factor));
            let pending_events = Rc::new(RefCell::new(Vec::new()));
            let polling = Rc::new(PollingState::default());

            let event_handler: IDirectManipulationViewportEventHandler =
                DirectManipulationEventHandler::new(
                    window,
                    Rc::clone(&scale_factor),
                    Rc::clone(&pending_events),
                    Rc::clone(&polling),
                )
                .into();

            let handler_cookie = viewport.AddEventHandler(Some(window), &event_handler)?;

            update_manager.Update(None)?;

            Ok(Self {
                manager,
                update_manager,
                viewport,
                _handler_cookie: handler_cookie,
                window,
                scale_factor,
                pending_events,
                polling,
            })
        }
    }

    pub fn set_scale_factor(&self, scale_factor: f32) {
        self.scale_factor.set(scale_factor);
    }

    fn viewport_is_busy(&self) -> bool {
        unsafe {
            matches!(
                self.viewport.GetStatus(),
                Ok(DIRECTMANIPULATION_RUNNING | DIRECTMANIPULATION_INERTIA)
            )
        }
    }

    pub fn on_pointer_hit_test(&self, wparam: WPARAM) -> bool {
        unsafe {
            let pointer_id = wparam.loword() as u32;
            let mut pointer_type = POINTER_INPUT_TYPE::default();
            if GetPointerType(pointer_id, &mut pointer_type).is_ok() && pointer_type == PT_TOUCHPAD
            {
                // Flush any pending ZoomToRect reset before binding a new contact so the
                // deferred READY->RUNNING->READY reset cannot race with or reject SetContact.
                if self.polling.reset_flush_until.get().is_some()
                    || self.polling.resetting_viewport.get()
                {
                    self.update_manager.Update(None).log_err();
                    if matches!(self.viewport.GetStatus(), Ok(DIRECTMANIPULATION_READY)) {
                        self.polling.on_reset_finished();
                    }
                }
                if matches!(
                    self.viewport.GetStatus(),
                    Ok(DIRECTMANIPULATION_DISABLED | DIRECTMANIPULATION_SUSPENDED)
                ) {
                    self.viewport.Enable().log_err();
                }
                let set_ok = self.viewport.SetContact(pointer_id).is_ok() || {
                    // Recover once if the viewport was left in a transient state.
                    self.viewport.Stop().log_err();
                    self.viewport.Enable().log_err();
                    self.polling.on_reset_finished();
                    self.viewport.SetContact(pointer_id).log_err().is_some()
                };
                if set_ok {
                    self.polling.on_contact_registered(Instant::now());
                    return true;
                }
            }
        }
        false
    }

    /// Returns true while DirectManipulation needs VSync frames to call [`Self::update`]:
    /// while a gesture or inertia is running, while a freshly registered touchpad contact is
    /// awaiting pan recognition, or while a `ZoomToRect` reset is flushing.
    pub fn needs_polling(&self) -> bool {
        self.polling
            .needs_polling_at(Instant::now(), self.viewport_is_busy())
    }

    /// Stops any active gesture when the window loses activation so VSync returns to idle and
    /// elastic overscroll receives a clean `TouchPhase::Ended`.
    pub fn cancel_if_active(&self) {
        if !self.needs_polling() {
            return;
        }
        unsafe {
            self.viewport.Stop().log_err();
            self.update_manager.Update(None).log_err();
        }
        self.polling.cancel_all();
    }

    pub fn update(&self) {
        unsafe {
            self.update_manager.Update(None).log_err();
        }
    }

    pub fn drain_events(&self) -> Vec<PlatformInput> {
        std::mem::take(&mut *self.pending_events.borrow_mut())
    }
}

impl Drop for DirectManipulationHandler {
    fn drop(&mut self) {
        unsafe {
            self.viewport.Stop().log_err();
            self.viewport.Abandon().log_err();
            self.manager.Deactivate(self.window).log_err();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureKind {
    None,
    Scroll,
    Pinch,
}

#[windows_core::implement(IDirectManipulationViewportEventHandler)]
struct DirectManipulationEventHandler {
    window: HWND,
    scale_factor: Rc<Cell<f32>>,
    gesture_kind: Cell<GestureKind>,
    last_scale: Cell<f32>,
    last_x_offset: Cell<f32>,
    last_y_offset: Cell<f32>,
    scroll_phase: Cell<TouchPhase>,
    pending_events: Rc<RefCell<Vec<PlatformInput>>>,
    polling: Rc<PollingState>,
}

impl DirectManipulationEventHandler {
    fn new(
        window: HWND,
        scale_factor: Rc<Cell<f32>>,
        pending_events: Rc<RefCell<Vec<PlatformInput>>>,
        polling: Rc<PollingState>,
    ) -> Self {
        Self {
            window,
            scale_factor,
            gesture_kind: Cell::new(GestureKind::None),
            last_scale: Cell::new(1.0),
            last_x_offset: Cell::new(0.0),
            last_y_offset: Cell::new(0.0),
            scroll_phase: Cell::new(TouchPhase::Started),
            pending_events,
            polling,
        }
    }

    fn end_gesture(&self) {
        let position = self.mouse_position();
        let modifiers = current_modifiers();
        match self.gesture_kind.get() {
            GestureKind::Scroll => {
                self.pending_events
                    .borrow_mut()
                    .push(PlatformInput::Scroll(ScrollEvent {
                        position,
                        delta: ScrollDelta::Pixels(point(px(0.0), px(0.0))),
                        modifiers,
                        touch_phase: TouchPhase::Ended,
                        source: ScrollSource::Pointer,
                    }));
            }
            GestureKind::Pinch => {
                self.pending_events
                    .borrow_mut()
                    .push(PlatformInput::Pinch(PinchEvent {
                        position,
                        delta: 0.0,
                        modifiers,
                        phase: TouchPhase::Ended,
                    }));
            }
            GestureKind::None => {}
        }
        self.gesture_kind.set(GestureKind::None);
    }

    fn mouse_position(&self) -> Point<Pixels> {
        let scale_factor = self.scale_factor.get();
        unsafe {
            let mut point: POINT = std::mem::zeroed();
            let _ = GetCursorPos(&mut point);
            let _ = ScreenToClient(self.window, &mut point);
            logical_point(point.x as f32, point.y as f32, scale_factor)
        }
    }
}

impl IDirectManipulationViewportEventHandler_Impl for DirectManipulationEventHandler_Impl {
    fn OnViewportStatusChanged(
        &self,
        viewport: windows_core::Ref<'_, IDirectManipulationViewport>,
        current: DIRECTMANIPULATION_STATUS,
        previous: DIRECTMANIPULATION_STATUS,
    ) -> windows_core::Result<()> {
        if current == previous {
            return Ok(());
        }

        // Handle our own ZoomToRect identity-reset cycle cleanly without disturbing any newly
        // registered touchpad contact or emitting synthetic gesture events.
        if self.polling.resetting_viewport.get() {
            if current == DIRECTMANIPULATION_READY {
                self.polling.on_reset_finished();
                self.last_scale.set(1.0);
                self.last_x_offset.set(0.0);
                self.last_y_offset.set(0.0);
            }
            return Ok(());
        }

        if current == DIRECTMANIPULATION_RUNNING {
            self.polling.on_status_running();
        } else if current == DIRECTMANIPULATION_INERTIA {
            self.polling.on_status_inertia();
        } else {
            self.polling.on_status_ready();
        }

        // A new gesture interrupted inertia, so end the old sequence.
        if current == DIRECTMANIPULATION_RUNNING && previous == DIRECTMANIPULATION_INERTIA {
            self.end_gesture();
        }

        // Zinc patch: the fingers lifted and the platform's momentum follows. Report the end of
        // the fingers' part as an `Ended` step with no movement, then let the momentum arrive as
        // `Moved` steps with no new `Started` - how macOS reports momentum - so elastic overscroll
        // can spring back on lift and leave the momentum alone, as Edge does.
        if current == DIRECTMANIPULATION_INERTIA
            && previous == DIRECTMANIPULATION_RUNNING
            && self.gesture_kind.get() == GestureKind::Scroll
        {
            self.pending_events
                .borrow_mut()
                .push(PlatformInput::Scroll(ScrollEvent {
                    position: self.mouse_position(),
                    delta: ScrollDelta::Pixels(point(px(0.0), px(0.0))),
                    modifiers: current_modifiers(),
                    touch_phase: TouchPhase::Ended,
                    source: ScrollSource::Pointer,
                }));
        }

        if current == DIRECTMANIPULATION_READY {
            self.end_gesture();

            // Reset the content transform so the viewport is ready for the next gesture.
            // Mark the reset cycle so MANUALUPDATE flushes it on the next frame and
            // OnContentUpdated ignores the synthetic snap-back transform.
            if self.last_scale.get() != 1.0
                || self.last_x_offset.get() != 0.0
                || self.last_y_offset.get() != 0.0
            {
                if let Some(viewport) = viewport.as_ref() {
                    self.polling.on_reset_started(Instant::now());
                    unsafe {
                        if viewport
                            .ZoomToRect(
                                0.0,
                                0.0,
                                DEFAULT_VIEWPORT_SIZE as f32,
                                DEFAULT_VIEWPORT_SIZE as f32,
                                false,
                            )
                            .log_err()
                            .is_none()
                        {
                            self.polling.on_reset_finished();
                        }
                    }
                }
            }

            self.last_scale.set(1.0);
            self.last_x_offset.set(0.0);
            self.last_y_offset.set(0.0);
        }

        Ok(())
    }

    fn OnViewportUpdated(
        &self,
        _viewport: windows_core::Ref<'_, IDirectManipulationViewport>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnContentUpdated(
        &self,
        _viewport: windows_core::Ref<'_, IDirectManipulationViewport>,
        content: windows_core::Ref<'_, IDirectManipulationContent>,
    ) -> windows_core::Result<()> {
        let content = content.as_ref().ok_or(E_POINTER)?;

        // Get the 6-element content transform: [scale, 0, 0, scale, tx, ty]
        let mut xform = [0.0f32; 6];
        unsafe {
            content.GetContentTransform(&mut xform)?;
        }

        let scale = xform[0];
        let scale_factor = self.scale_factor.get();
        let x_offset = xform[4] / scale_factor;
        let y_offset = xform[5] / scale_factor;

        if scale == 0.0 {
            return Ok(());
        }

        // Ignore synthetic snap-back transforms produced while ZoomToRect resets the viewport.
        if self.polling.resetting_viewport.get() {
            self.last_scale.set(scale);
            self.last_x_offset.set(x_offset);
            self.last_y_offset.set(y_offset);
            return Ok(());
        }

        let last_scale = self.last_scale.get();
        let last_x = self.last_x_offset.get();
        let last_y = self.last_y_offset.get();

        if float_equals(scale, last_scale)
            && float_equals(x_offset, last_x)
            && float_equals(y_offset, last_y)
        {
            return Ok(());
        }

        let position = self.mouse_position();
        let modifiers = current_modifiers();

        // Direct Manipulation reports both translation and scale in every content update.
        // Translation values can shift during a pinch due to the zoom center shifting.
        // We classify each gesture as either scroll or pinch and only emit one type of event.
        // We allow Scroll -> Pinch (a pinch can start with a small pan) but not the reverse.
        if !float_equals(scale, 1.0) {
            if self.gesture_kind.get() != GestureKind::Pinch {
                self.end_gesture();
                self.gesture_kind.set(GestureKind::Pinch);
                self.pending_events
                    .borrow_mut()
                    .push(PlatformInput::Pinch(PinchEvent {
                        position,
                        delta: 0.0,
                        modifiers,
                        phase: TouchPhase::Started,
                    }));
            }
        } else if self.gesture_kind.get() == GestureKind::None {
            self.gesture_kind.set(GestureKind::Scroll);
            self.scroll_phase.set(TouchPhase::Started);
        }

        match self.gesture_kind.get() {
            GestureKind::Scroll => {
                let dx = x_offset - last_x;
                let dy = y_offset - last_y;
                let touch_phase = self.scroll_phase.get();
                self.scroll_phase.set(TouchPhase::Moved);
                self.pending_events
                    .borrow_mut()
                    .push(PlatformInput::Scroll(ScrollEvent {
                        position,
                        delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                        modifiers,
                        touch_phase,
                        source: ScrollSource::Pointer,
                    }));
            }
            GestureKind::Pinch => {
                let scale_delta = scale / last_scale;
                self.pending_events
                    .borrow_mut()
                    .push(PlatformInput::Pinch(PinchEvent {
                        position,
                        delta: scale_delta - 1.0,
                        modifiers,
                        phase: TouchPhase::Moved,
                    }));
            }
            GestureKind::None => {}
        }

        self.last_scale.set(scale);
        self.last_x_offset.set(x_offset);
        self.last_y_offset.set(y_offset);

        Ok(())
    }
}

fn float_equals(f1: f32, f2: f32) -> bool {
    const EPSILON_SCALE: f32 = 0.00001;
    (f1 - f2).abs() < EPSILON_SCALE * f1.abs().max(f2.abs()).max(EPSILON_SCALE)
}

#[cfg(test)]
mod tests {
    use super::{CONTACT_POLL_WINDOW, PollingState};
    use std::time::{Duration, Instant};

    #[test]
    fn contact_registration_keeps_polling_until_running_or_timeout() {
        let state = PollingState::default();
        let t0 = Instant::now();
        assert!(!state.needs_polling_at(t0, false));

        // DM_POINTERHITTEST registers contact while viewport is still READY.
        state.on_contact_registered(t0);
        assert!(state.needs_polling_at(t0 + Duration::from_millis(16), false));
        assert!(state.needs_polling_at(t0 + Duration::from_millis(200), false));

        // Once pan starts and finishes, polling stops immediately (no wasted idle frames).
        state.on_status_running();
        assert!(state.needs_polling_at(t0 + Duration::from_millis(250), false));
        state.on_status_ready();
        assert!(!state.needs_polling_at(t0 + Duration::from_millis(260), false));

        // If the user rests fingers without moving, polling expires cleanly after the grace window.
        state.on_contact_registered(t0);
        assert!(!state.needs_polling_at(t0 + CONTACT_POLL_WINDOW + Duration::from_millis(1), false));
    }

    #[test]
    fn zoom_to_rect_reset_keeps_polling_and_preserves_new_contact() {
        let state = PollingState::default();
        let t0 = Instant::now();

        state.on_status_running();
        state.on_status_ready();
        state.on_reset_started(t0);
        assert!(state.resetting_viewport.get());
        assert!(state.needs_polling_at(t0 + Duration::from_millis(16), false));

        // A new contact arrives while ZoomToRect is flushing; finishing the reset must not
        // clear the new contact's polling window.
        state.on_contact_registered(t0 + Duration::from_millis(10));
        state.on_reset_finished();
        assert!(!state.resetting_viewport.get());
        assert!(state.needs_polling_at(t0 + Duration::from_millis(30), false));
    }

    #[test]
    fn viewport_busy_overrides_cached_active_flag() {
        let state = PollingState::default();
        let t0 = Instant::now();
        assert!(state.needs_polling_at(t0, true));
    }
}
