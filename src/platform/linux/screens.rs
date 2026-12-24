//! Monitors, the area without panels, and the pointer. In physical pixels.

use anyhow::Result;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

use super::rules::{self, Area, Session};
use super::session;
use super::x11::{area, x11, X11};
use crate::platform::traits::ScreenRect;

/// The primary one comes first.
fn monitors(x: &X11) -> Result<Vec<Area>> {
    let reply = x.conn.randr_get_monitors(x.root, true)?.reply();
    let mut monitors = reply.map_or_else(|_| Vec::new(), |reply| reply.monitors);
    monitors.sort_by_key(|monitor| !monitor.primary);
    if monitors.is_empty() {
        return Ok(vec![x.area_of(x.root)?]);
    }
    let areas = monitors.iter().map(|m| area(m.x, m.y, m.width, m.height));
    Ok(areas.collect())
}

/// What panels leave free on the current desktop, over all monitors.
fn free_area(x: &X11) -> Result<Option<Area>> {
    let numbers = |name| x.numbers(x.root, name, AtomEnum::CARDINAL);
    let desktop = numbers(x.atoms._NET_CURRENT_DESKTOP)?;
    let desktop = desktop.first().map_or(0, |desktop| *desktop as usize);
    let areas = numbers(x.atoms._NET_WORKAREA)?;
    let (areas, _) = areas.as_chunks::<4>();
    let area = areas.get(desktop).or(areas.first());
    Ok(area.map(|area| {
        let [left, top, width, height] = area.map(|n| n as i32);
        Area {
            left,
            top,
            right: left.saturating_add(width),
            bottom: top.saturating_add(height),
        }
    }))
}

/// For the monitor `rect` finds, or else the primary one.
fn work_area(rect: impl FnOnce(&X11) -> Result<Option<Area>>) -> Option<ScreenRect> {
    // Wayland does not let an app place its windows.
    if session::current() != Session::X11 {
        return None;
    }
    let find = || {
        let x = x11()?;
        let monitors = monitors(x)?;
        let rect = rect(x)?.or(monitors.first().copied());
        let free = free_area(x)?;
        anyhow::Ok(rect.and_then(|rect| rules::work_area(&monitors, free, rect)))
    };
    let area = find().unwrap_or_else(|e| {
        tracing::debug!("work area unavailable: {e:#}");
        None
    });
    area.map(|area| ScreenRect {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    })
}

pub fn work_area_for_rect(rect: ScreenRect) -> Option<ScreenRect> {
    let area = Area {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    work_area(|_| Ok(Some(area)))
}

pub fn work_area_for_foreground() -> Option<ScreenRect> {
    work_area(|x| {
        let window = x.active_window()?;
        // It may have been closed since.
        Ok(window.and_then(|window| x.area_of(window).ok()))
    })
}

pub fn cursor_position() -> Option<(i32, i32)> {
    if session::current() != Session::X11 {
        return None;
    }
    let x = x11().ok()?;
    let pointer = x.conn.query_pointer(x.root).ok()?.reply().ok()?;
    Some((pointer.root_x.into(), pointer.root_y.into()))
}
