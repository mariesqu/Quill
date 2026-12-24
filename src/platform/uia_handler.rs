//! Lets UI Automation call a closure when something happens.

use windows::core::{implement, Result};
use windows::Win32::UI::Accessibility::{
    IUIAutomationElement, IUIAutomationEventHandler, IUIAutomationEventHandler_Impl,
    IUIAutomationFocusChangedEventHandler, IUIAutomationFocusChangedEventHandler_Impl,
    UIA_EVENT_ID,
};

/// Called on any thread of UI Automation. It must return quickly.
type OnEvent = Box<dyn Fn() + Send + Sync>;

#[implement(IUIAutomationEventHandler)]
struct Events(OnEvent);

impl IUIAutomationEventHandler_Impl for Events_Impl {
    fn HandleAutomationEvent(
        &self,
        _element: Option<&IUIAutomationElement>,
        _event: UIA_EVENT_ID,
    ) -> Result<()> {
        (self.0)();
        Ok(())
    }
}

#[implement(IUIAutomationFocusChangedEventHandler)]
struct Focus(OnEvent);

impl IUIAutomationFocusChangedEventHandler_Impl for Focus_Impl {
    fn HandleFocusChangedEvent(&self, _element: Option<&IUIAutomationElement>) -> Result<()> {
        (self.0)();
        Ok(())
    }
}

/// For `IUIAutomation::AddAutomationEventHandler`.
pub fn for_events(on_event: impl Fn() + Send + Sync + 'static) -> IUIAutomationEventHandler {
    Events(Box::new(on_event)).into()
}

/// For `IUIAutomation::AddFocusChangedEventHandler`.
pub fn for_focus(
    on_event: impl Fn() + Send + Sync + 'static,
) -> IUIAutomationFocusChangedEventHandler {
    Focus(Box::new(on_event)).into()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use windows::core::{IUnknown, Interface};
    use windows::Win32::Foundation::E_NOINTERFACE;

    use super::*;

    #[test]
    fn a_handler_calls_its_closure_and_goes_with_the_last_reference() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let handler = for_events(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        // As UI Automation does it.
        let unknown: IUnknown = handler.cast().unwrap();
        let again: IUIAutomationEventHandler = unknown.cast().unwrap();
        let other = unknown.cast::<IUIAutomationFocusChangedEventHandler>();
        assert_eq!(other.unwrap_err().code(), E_NOINTERFACE);
        // SAFETY: the element is not used.
        unsafe { again.HandleAutomationEvent(None, UIA_EVENT_ID(0)) }.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop((handler, unknown));
        assert_eq!(Arc::strong_count(&calls), 2, "`again` still needs it");
        drop(again);
        assert_eq!(Arc::strong_count(&calls), 1);

        let counter = Arc::clone(&calls);
        let handler = for_focus(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        // SAFETY: the element is not used.
        unsafe { handler.HandleFocusChangedEvent(None) }.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        drop(handler);
        assert_eq!(Arc::strong_count(&calls), 1);
    }
}
