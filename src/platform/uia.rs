//! `IUIAutomation` wrapper: focused element + selected text + bounds.
//!
//! Thread-local singleton — COM is initialized once per thread on first access.
//! All methods are synchronous; callers that need async must spawn a blocking
//! task.

use std::cell::RefCell;
use std::sync::mpsc::Sender;

use anyhow::{anyhow, Context, Result};
use windows::Win32::Foundation::{BOOL, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayGetVartype, SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationEventHandler,
    IUIAutomationFocusChangedEventHandler, IUIAutomationTextPattern, IUIAutomationTextRange,
    TreeScope_Subtree, UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_TextPatternId,
    UIA_Text_TextSelectionChangedEventId,
};

use super::caret::FocusEvent;
use super::selection::{CaretQuery, FocusedControl};
use super::traits::ScreenRect;
use super::uia_handler;

pub struct Uia {
    automation: IUIAutomation,
}

thread_local! {
    static UIA_TLS: RefCell<Option<Uia>> = const { RefCell::new(None) };
}

impl Uia {
    /// Access a thread-local UIA instance.  Lazily initialises COM on first call.
    pub fn with<R>(f: impl FnOnce(&Uia) -> R) -> Result<R> {
        UIA_TLS.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if borrow.is_none() {
                *borrow = Some(Uia::new()?);
            }
            Ok(f(borrow.as_ref().unwrap()))
        })
    }

    fn new() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // S_OK (0) and S_FALSE (1) are both success (S_FALSE = already init on thread).
            // RPC_E_CHANGED_MODE means another apartment type was already set — still usable.
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(anyhow!("CoInitializeEx failed: 0x{:08X}", hr.0));
            }
        }

        let automation: IUIAutomation = unsafe {
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .context("CoCreateInstance(CUIAutomation)")?
        };

        Ok(Self { automation })
    }

    /// Return the currently focused UI element.
    pub fn focused_element(&self) -> Result<IUIAutomationElement> {
        unsafe {
            self.automation
                .GetFocusedElement()
                .context("GetFocusedElement")
        }
    }

    /// Return the selected text from the focused element, or `None` if the
    /// element doesn't support the Text pattern or nothing is selected.
    pub fn selected_text(&self) -> Result<Option<String>> {
        let element = self.focused_element()?;
        let Some(pattern) = get_text_pattern(&element)? else {
            return Ok(None);
        };

        let ranges = unsafe { pattern.GetSelection().context("GetSelection")? };
        let count = unsafe { ranges.Length().context("ranges.Length")? };
        if count == 0 {
            return Ok(None);
        }

        let mut combined = String::new();
        for i in 0..count {
            let range: IUIAutomationTextRange =
                unsafe { ranges.GetElement(i).context("ranges.GetElement")? };
            let bstr = unsafe { range.GetText(-1).context("range.GetText")? };
            let s = bstr.to_string();
            // Rich-text editors expose a single contiguous selection as
            // multiple ranges (one per run / style change). Inserting a
            // space between them corrupts the captured text — e.g. a
            // bolded word in the middle of a sentence would come back as
            // "Hello bold world" instead of "Hello bold world" with no
            // extra whitespace. Concatenate with empty string.
            combined.push_str(&s);
        }

        // Outer whitespace belongs to the selection; only whitespace is none.
        Ok(Some(combined).filter(|text| !text.trim().is_empty()))
    }

    /// Return the bounding rectangle of the current text selection (union of
    /// all selected ranges), or `None` if there is no selection or the element
    /// doesn't support the Text pattern.
    pub fn selection_bounds(&self) -> Result<Option<ScreenRect>> {
        let element = self.focused_element()?;
        selection_bounds_for(&element)
    }

    /// Bounding rectangle of the currently focused UI element as a whole —
    /// e.g. the entire text area in a document editor. NOT the caret itself.
    ///
    /// Used as a fallback anchor for near-caret overlay positioning when
    /// `selection_bounds()` returns `None` (focus in a non-text control,
    /// empty selection, or Text pattern unsupported).
    pub fn element_bounds(&self) -> Result<Option<ScreenRect>> {
        let element = self.focused_element()?;
        let rect: RECT = unsafe {
            element
                .CurrentBoundingRectangle()
                .context("CurrentBoundingRectangle")?
        };
        Ok(Some(ScreenRect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }))
    }

    /// Combined lookup for the pencil-controller hot path: check whether
    /// `element` is editable, and return a rect the pencil can anchor to.
    /// Prefers the caret/selection rect (so the pencil appears next to where the
    /// user is actually typing) and falls back to the full element bounding rect
    /// when the caret rect is unavailable (control doesn't support the Text
    /// pattern, or `GetBoundingRectangles` returned empty for a collapsed caret).
    fn caret_or_element_bounds(&self, element: &IUIAutomationElement) -> Result<FocusedControl> {
        let editable = self.is_editable_text(element).unwrap_or(false);

        // Only bother with the caret lookup when the control is actually
        // editable. For non-editable focus events the pencil is hidden
        // anyway — no point paying the extra COM cost.
        if editable {
            if let Ok(Some(caret)) = selection_bounds_for(element) {
                return Ok(FocusedControl {
                    rect: caret,
                    editable: true,
                    has_selection: true,
                });
            }
        }

        let rect: RECT = unsafe {
            element
                .CurrentBoundingRectangle()
                .context("CurrentBoundingRectangle")?
        };
        Ok(FocusedControl {
            rect: ScreenRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            editable,
            has_selection: false,
        })
    }

    /// Return `true` if `element` is an editable text control (Edit or
    /// Document), is enabled, and supports the UIA Text pattern.
    pub fn is_editable_text(&self, element: &IUIAutomationElement) -> Result<bool> {
        let control_type = unsafe { element.CurrentControlType().context("CurrentControlType")? };
        let is_edit_or_doc =
            control_type == UIA_EditControlTypeId || control_type == UIA_DocumentControlTypeId;
        // CurrentName() is a cross-process COM call with measurable
        // latency; it fires on EVERY focus event today. Gate the whole
        // diagnostic block on TRACE — release and debug-INFO paths skip
        // the call entirely.
        if tracing::enabled!(tracing::Level::TRACE) {
            let name = unsafe {
                element
                    .CurrentName()
                    .ok()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            };
            tracing::trace!(
                control_type = control_type.0,
                is_edit_or_doc,
                name = %name,
                "is_editable_text: inspecting element"
            );
        }
        if !is_edit_or_doc {
            return Ok(false);
        }
        let enabled: BOOL = unsafe { element.CurrentIsEnabled().context("CurrentIsEnabled")? };
        if !enabled.as_bool() {
            return Ok(false);
        }
        let pattern = get_text_pattern(element)?;
        Ok(pattern.is_some())
    }
}

/// The control with the focus, and word of every change of its selection. See
/// [`super::selection::FocusedText`], which the other systems have as well.
///
/// Use it on one thread that has no window: UI Automation demands that of
/// whoever wants to be told about events.
pub struct FocusedText {
    events: Sender<FocusEvent>,
    /// Some apps tell only UI Automation about the focus.
    focus: Option<IUIAutomationFocusChangedEventHandler>,
    /// The control of the last `look`, if text can be typed there.
    editable: Option<IUIAutomationElement>,
    followed: Option<(IUIAutomationElement, IUIAutomationEventHandler)>,
}

impl FocusedText {
    pub fn new(events: Sender<FocusEvent>) -> Self {
        Self {
            events,
            focus: None,
            editable: None,
            followed: None,
        }
    }

    pub fn look(&mut self) -> Option<CaretQuery> {
        // `Uia::with` lazily initialises COM + IUIAutomation on the calling
        // thread's first call.
        Uia::with(|uia| {
            self.editable = None;
            let Ok(element) = uia.focused_element() else {
                return Ok(None);
            };
            let control = uia.caret_or_element_bounds(&element)?;
            self.editable = control.editable.then_some(element);
            Ok(Some(control))
        })
        .ok()
    }

    pub fn follow(&mut self) {
        let _ = Uia::with(|uia| {
            if self.focus.is_none() {
                self.focus = self.follow_focus(uia);
            }
            let is_followed = match (&self.followed, &self.editable) {
                // SAFETY: both are elements of UI Automation.
                (Some((old, _)), Some(new)) => unsafe { uia.automation.CompareElements(old, new) }
                    .is_ok_and(|is_same| is_same.as_bool()),
                (None, None) => true,
                _ => false,
            };
            if !is_followed {
                self.unfollow(uia);
                self.followed = self.follow_selection(uia);
            }
        });
    }

    fn follow_focus(&self, uia: &Uia) -> Option<IUIAutomationFocusChangedEventHandler> {
        let events = self.events.clone();
        let handler = uia_handler::for_focus(move || {
            let _ = events.send(FocusEvent::FocusChanged);
        });
        // SAFETY: the handler may be called on any thread.
        let added = unsafe { uia.automation.AddFocusChangedEventHandler(None, &handler) };
        added
            .inspect_err(|e| tracing::debug!("the focus is not followed: {e}"))
            .is_ok()
            .then_some(handler)
    }

    fn follow_selection(
        &self,
        uia: &Uia,
    ) -> Option<(IUIAutomationElement, IUIAutomationEventHandler)> {
        let element = self.editable.clone()?;
        let events = self.events.clone();
        let handler = uia_handler::for_events(move || {
            let _ = events.send(FocusEvent::SelectionChanged);
        });
        // In a document, a part of it may tell.
        let (event, scope) = (UIA_Text_TextSelectionChangedEventId, TreeScope_Subtree);
        // SAFETY: the handler may be called on any thread.
        let added = unsafe {
            uia.automation
                .AddAutomationEventHandler(event, &element, scope, None, &handler)
        };
        added
            .inspect_err(|e| tracing::debug!("the selection is not followed: {e}"))
            .is_ok()
            .then_some((element, handler))
    }

    fn unfollow(&mut self, uia: &Uia) {
        if let Some((element, handler)) = self.followed.take() {
            let event = UIA_Text_TextSelectionChangedEventId;
            // SAFETY: with what `follow_selection` has added. Fails if the
            // control is gone, and then there is nothing to do.
            let _ = unsafe {
                uia.automation
                    .RemoveAutomationEventHandler(event, &element, &handler)
            };
        }
    }
}

impl Drop for FocusedText {
    fn drop(&mut self) {
        if self.focus.is_none() && self.followed.is_none() {
            return;
        }
        let _ = Uia::with(|uia| {
            self.unfollow(uia);
            if let Some(handler) = self.focus.take() {
                // SAFETY: `follow_focus` has added it.
                let _ = unsafe { uia.automation.RemoveFocusChangedEventHandler(&handler) };
            }
        });
    }
}

/// Shared implementation for `selection_bounds` / the caret path in
/// `caret_or_element_bounds` — computes the union of all
/// selection-range bounding rectangles for `element`. Returns `Ok(None)` when
/// the element lacks the Text pattern, the selection is empty, or all ranges
/// produced zero rectangles (collapsed caret in providers that don't emit a
/// 1px insertion-point rect).
fn selection_bounds_for(element: &IUIAutomationElement) -> Result<Option<ScreenRect>> {
    let Some(pattern) = get_text_pattern(element)? else {
        return Ok(None);
    };

    let ranges = unsafe { pattern.GetSelection().context("GetSelection")? };
    let count = unsafe { ranges.Length().context("ranges.Length")? };
    if count == 0 {
        return Ok(None);
    }

    let mut union = ScreenRect {
        left: i32::MAX,
        top: i32::MAX,
        right: i32::MIN,
        bottom: i32::MIN,
    };
    let mut any_rect = false;
    for i in 0..count {
        let range: IUIAutomationTextRange =
            unsafe { ranges.GetElement(i).context("ranges.GetElement")? };
        let rects_safearray = unsafe {
            range
                .GetBoundingRectangles()
                .context("GetBoundingRectangles")?
        };
        // SAFETY: rects_safearray is a raw SAFEARRAY pointer returned by Windows.
        let rects = unsafe { safearray_to_f64_vec(rects_safearray)? };
        // Each entry in the flat array is a (left, top, width, height) quad.
        for chunk in rects.as_chunks::<4>().0 {
            let l = chunk[0] as i32;
            let t = chunk[1] as i32;
            let w = chunk[2] as i32;
            let h = chunk[3] as i32;
            union.left = union.left.min(l);
            union.top = union.top.min(t);
            union.right = union.right.max(l + w);
            union.bottom = union.bottom.max(t + h);
            any_rect = true;
        }
    }
    if !any_rect {
        return Ok(None);
    }
    Ok(Some(union))
}

/// Try to get the `IUIAutomationTextPattern` from `element`.
///
/// Returns `Ok(None)` if the element does not support the Text pattern (the
/// COM query returns `E_NOINTERFACE` or the element doesn't expose it).
fn get_text_pattern(element: &IUIAutomationElement) -> Result<Option<IUIAutomationTextPattern>> {
    // GetCurrentPatternAs performs QueryInterface directly; it returns an error
    // (typically E_NOINTERFACE or UIA_E_NOTSUPPORTED) when the pattern is
    // absent.  We treat that as Ok(None) — not an error worth propagating.
    match unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) } {
        Ok(pattern) => Ok(Some(pattern)),
        Err(e) => {
            use windows::Win32::Foundation::E_NOINTERFACE;
            // If the element simply doesn't implement the pattern, return None.
            // For any other error, propagate it so the caller knows something
            // unexpected happened.
            if e.code() == E_NOINTERFACE {
                Ok(None)
            } else {
                // Some hosts return S_OK with a null pointer when the pattern is
                // unsupported — but GetCurrentPatternAs will fail to from_abi a
                // null, producing a different HRESULT.  Treat any failure as
                // "pattern not available" since the UIA spec permits multiple
                // success/failure paths for absent patterns.
                tracing::debug!("GetCurrentPatternAs failed ({e}); treating as no text pattern");
                Ok(None)
            }
        }
    }
}

/// RAII wrapper that guarantees a SAFEARRAY returned by UIA is destroyed
/// exactly once — even when `to_vec()` panics mid-copy (OOM, etc.).
///
/// Without this, the earlier straight-line version would leak the array
/// on any panic between `SafeArrayAccessData` and `SafeArrayDestroy`.
struct SafeArrayOwned {
    array: *mut windows::Win32::System::Com::SAFEARRAY,
    locked: bool,
}

impl Drop for SafeArrayOwned {
    fn drop(&mut self) {
        unsafe {
            if self.locked {
                SafeArrayUnaccessData(self.array).ok();
            }
            SafeArrayDestroy(self.array).ok();
        }
    }
}

/// Copy the `f64` values out of a `SAFEARRAY` returned by UIA.
///
/// # Safety
///
/// `array` must be a valid pointer to a `SAFEARRAY` of `VT_R8` (f64) as
/// produced by `IUIAutomationTextRange::GetBoundingRectangles`, or null.
unsafe fn safearray_to_f64_vec(
    array: *mut windows::Win32::System::Com::SAFEARRAY,
) -> Result<Vec<f64>> {
    if array.is_null() {
        return Ok(Vec::new());
    }

    // Take ownership immediately so the array is destroyed on any exit
    // path, including a panic inside `slice.to_vec()`.
    let mut owned = SafeArrayOwned {
        array,
        locked: false,
    };

    // Verify the SAFEARRAY really contains VT_R8 (f64) values before we
    // reinterpret its buffer as `*const f64`. UIA should always produce
    // VT_R8 for GetBoundingRectangles, but a driver bug or future API
    // change handing us e.g. VT_I4 would silently produce garbage
    // rectangles if we skipped this check. VT_R8 == 5.
    let vt = SafeArrayGetVartype(owned.array).context("SafeArrayGetVartype")?;
    if vt.0 != 5 {
        return Ok(Vec::new());
    }

    let lbound = SafeArrayGetLBound(owned.array, 1).context("SafeArrayGetLBound")?;
    let ubound = SafeArrayGetUBound(owned.array, 1).context("SafeArrayGetUBound")?;
    // An empty SAFEARRAY reports ubound < lbound (e.g. lbound=0, ubound=-1).
    // Without this guard the `(ubound - lbound + 1)` subtraction below would
    // either underflow the i32 arithmetic or cast to a huge `usize`,
    // producing a bogus `from_raw_parts` with a giant length and a segfault.
    if ubound < lbound {
        return Ok(Vec::new());
    }
    let len = (ubound - lbound + 1) as usize;

    if len == 0 {
        return Ok(Vec::new());
    }

    let mut data_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    SafeArrayAccessData(owned.array, &mut data_ptr).context("SafeArrayAccessData")?;
    owned.locked = true;
    // Defensive null check — SafeArrayAccessData *should* always give us a
    // valid pointer after returning Ok, but if a driver ever hands back a
    // null `data_ptr` without failing the HRESULT, `from_raw_parts` on a
    // null base with non-zero len is instant UB. Better to return empty.
    if data_ptr.is_null() {
        return Ok(Vec::new());
    }
    let slice = std::slice::from_raw_parts(data_ptr as *const f64, len);
    let vec = slice.to_vec();
    // Let `SafeArrayOwned::drop` unlock + destroy — single code path for
    // both the happy case and any panic/early-return above. Calling
    // SafeArrayUnaccessData eagerly here would just duplicate that logic
    // and risk a stale `locked` flag if the explicit unlock silently
    // failed.
    Ok(vec)
}
