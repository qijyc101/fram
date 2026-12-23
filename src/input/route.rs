//! Input routing: decides whether a mouse event inside a pane belongs to the terminal
//! application (mouse reporting), to the client-local terminal handling (scroll/selection), or
//! to the multiplexer itself.

use crate::layout::Hit;
use crate::model::PaneId;
use crate::protocol::{Mods, MouseButtonDto, MouseKindDto, MouseReporting, PaneModes};

/// Where an input event is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Multiplexer gestures (focus, resize, tabs, context menus).
    App,
    /// Forwarded to the application inside the pane (it enabled mouse reporting).
    TerminalReport,
    /// Handled locally for the terminal pane (scrollback, selection, focus click).
    TerminalLocal,
    /// Dropped.
    Ignore,
}

/// Classifies a mouse event by the hit region it landed on.
///
/// * Anything outside pane content (borders, dividers, tabs, sidebar, empty workspace) is
///   always [`Route::App`].
/// * Inside pane content: events only reach the terminal/application when that pane is focused;
///   otherwise the event is dropped ([`Route::Ignore`]). For the focused pane, when its
///   application enabled mouse reporting, mouse events go to the application
///   ([`Route::TerminalReport`]), with one exception: holding Alt redirects clicks, drags and
///   motion to the client-local terminal behavior ([`Route::TerminalLocal`]) for local
///   selection/scrollback. Mouse wheel events are never overridden by Alt: applications use
///   Alt+wheel for their own gestures (for example horizontal scrolling), so wheel events with
///   modifiers are always reported when mouse reporting is on.
/// * If no runtime modes are available for the pane, the event is dropped.
pub fn route_mouse(
    hit: &Hit,
    focused: Option<PaneId>,
    modes: Option<&PaneModes>,
    mods: Mods,
    kind: MouseKindDto,
    _button: Option<MouseButtonDto>,
) -> Route {
    match hit {
        Hit::PaneContent { pane, .. } => {
            if focused != Some(*pane) {
                return Route::Ignore;
            }
            match modes {
                Some(pane_modes) => {
                    let wheel = matches!(
                        kind,
                        MouseKindDto::WheelUp
                            | MouseKindDto::WheelDown
                            | MouseKindDto::WheelLeft
                            | MouseKindDto::WheelRight
                    );
                    if pane_modes.mouse_reporting != MouseReporting::Off && (!mods.alt || wheel) {
                        Route::TerminalReport
                    } else {
                        Route::TerminalLocal
                    }
                }
                None => Route::Ignore,
            }
        }
        _ => Route::App,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{DividerTarget, EdgeMask, SplitPath};
    use crate::model::{Axis, TabId};
    use crate::protocol::KeyChord;

    fn modes(reporting: MouseReporting) -> PaneModes {
        PaneModes {
            mouse_reporting: reporting,
            ..PaneModes::default()
        }
    }

    fn non_content_hits() -> Vec<Hit> {
        vec![
            Hit::Outside,
            Hit::SidebarItem(1),
            Hit::SidebarEmpty,
            Hit::SidebarResize,
            Hit::SidebarToggle,
            Hit::Tab(2),
            Hit::TabClose(2),
            Hit::TabAdd,
            Hit::TabBarEmpty,
            Hit::HintBar,
            Hit::Divider {
                path: SplitPath(vec![]),
                axis: Axis::Horizontal,
            },
            Hit::PaneBorder {
                pane: 3,
                floating: false,
                edges: EdgeMask(EdgeMask::TOP),
            },
            Hit::PaneBorder {
                pane: 3,
                floating: true,
                edges: EdgeMask(EdgeMask::TOP),
            },
            Hit::DividerJunction {
                dividers: vec![
                    DividerTarget {
                        path: SplitPath(vec![false]),
                        axis: Axis::Horizontal,
                    },
                    DividerTarget {
                        path: SplitPath(vec![false, false]),
                        axis: Axis::Vertical,
                    },
                ],
            },
            Hit::WorkspaceEmpty { wx: 1, wy: 2 },
        ]
    }

    fn mouse_samples() -> Vec<(MouseKindDto, Option<MouseButtonDto>)> {
        vec![
            (MouseKindDto::Down, Some(MouseButtonDto::Left)),
            (MouseKindDto::Up, Some(MouseButtonDto::Left)),
            (MouseKindDto::Drag, Some(MouseButtonDto::Left)),
            (MouseKindDto::Down, Some(MouseButtonDto::Middle)),
            (MouseKindDto::Up, Some(MouseButtonDto::Middle)),
            (MouseKindDto::Down, Some(MouseButtonDto::Right)),
            (MouseKindDto::Move, None),
            (MouseKindDto::WheelUp, None),
            (MouseKindDto::WheelDown, None),
            (MouseKindDto::WheelLeft, None),
            (MouseKindDto::WheelRight, None),
        ]
    }

    #[test]
    fn non_content_hits_always_route_to_the_app() {
        for hit in non_content_hits() {
            for (kind, button) in mouse_samples() {
                for reporting in [
                    MouseReporting::Off,
                    MouseReporting::Click,
                    MouseReporting::Drag,
                    MouseReporting::Motion,
                ] {
                    let pane_modes = modes(reporting);
                    for alt in [false, true] {
                        let mods = Mods {
                            alt,
                            ..Mods::default()
                        };
                        assert_eq!(
                            route_mouse(&hit, Some(3), Some(&pane_modes), mods, kind, button),
                            Route::App,
                            "hit {hit:?} kind {kind:?} reporting {reporting:?} alt {alt}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pane_content_matrix() {
        let hit = Hit::PaneContent {
            pane: 3,
            col: 4,
            row: 5,
        };
        for (kind, button) in mouse_samples() {
            for reporting in [
                MouseReporting::Off,
                MouseReporting::Click,
                MouseReporting::Drag,
                MouseReporting::Motion,
            ] {
                let pane_modes = modes(reporting);
                for alt in [false, true] {
                    let mods = Mods {
                        alt,
                        shift: true,
                        ..Mods::default()
                    };
                    let wheel = matches!(
                        kind,
                        MouseKindDto::WheelUp
                            | MouseKindDto::WheelDown
                            | MouseKindDto::WheelLeft
                            | MouseKindDto::WheelRight
                    );
                    let expected = if reporting != MouseReporting::Off && (!alt || wheel) {
                        Route::TerminalReport
                    } else {
                        Route::TerminalLocal
                    };
                    for focused in [None, Some(3), Some(9)] {
                        let expected = if focused == Some(3) {
                            expected
                        } else {
                            Route::Ignore
                        };
                        assert_eq!(
                            route_mouse(&hit, focused, Some(&pane_modes), mods, kind, button),
                            expected,
                            "kind {kind:?} button {button:?} reporting {reporting:?} alt {alt} focused {focused:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn missing_modes_inside_content_is_ignored() {
        let hit = Hit::PaneContent {
            pane: 3,
            col: 0,
            row: 0,
        };
        assert_eq!(
            route_mouse(
                &hit,
                Some(3),
                None,
                Mods::default(),
                MouseKindDto::Down,
                Some(MouseButtonDto::Left)
            ),
            Route::Ignore
        );
    }

    #[test]
    fn other_modifiers_do_not_affect_classification() {
        let hit = Hit::PaneContent {
            pane: 3,
            col: 0,
            row: 0,
        };
        let pane_modes = modes(MouseReporting::Drag);
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        };
        assert_eq!(
            route_mouse(
                &hit,
                Some(3),
                Some(&pane_modes),
                ctrl_shift,
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left)
            ),
            Route::TerminalReport
        );
        let alt_override = Mods {
            alt: true,
            ctrl: true,
            ..Mods::default()
        };
        assert_eq!(
            route_mouse(
                &hit,
                Some(3),
                Some(&pane_modes),
                alt_override,
                MouseKindDto::Drag,
                Some(MouseButtonDto::Left)
            ),
            Route::TerminalLocal
        );
    }

    #[test]
    fn alt_override_routes_non_wheel_events_locally_in_every_reporting_mode() {
        let hit = Hit::PaneContent {
            pane: 7,
            col: 2,
            row: 3,
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        for reporting in [
            MouseReporting::Click,
            MouseReporting::Drag,
            MouseReporting::Motion,
        ] {
            let pane_modes = modes(reporting);
            for (kind, button) in mouse_samples() {
                assert_eq!(
                    route_mouse(
                        &hit,
                        Some(7),
                        Some(&pane_modes),
                        Mods::default(),
                        kind,
                        button
                    ),
                    Route::TerminalReport,
                    "without alt {kind:?} {button:?} {reporting:?}"
                );
                let wheel = matches!(
                    kind,
                    MouseKindDto::WheelUp
                        | MouseKindDto::WheelDown
                        | MouseKindDto::WheelLeft
                        | MouseKindDto::WheelRight
                );
                let expected = if wheel {
                    Route::TerminalReport
                } else {
                    Route::TerminalLocal
                };
                assert_eq!(
                    route_mouse(&hit, Some(7), Some(&pane_modes), alt, kind, button),
                    expected,
                    "with alt {kind:?} {button:?} {reporting:?}"
                );
            }
        }
    }

    #[test]
    fn alt_wheel_is_reported_so_apps_can_use_alt_scroll_gestures() {
        let hit = Hit::PaneContent {
            pane: 7,
            col: 2,
            row: 3,
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        for reporting in [
            MouseReporting::Click,
            MouseReporting::Drag,
            MouseReporting::Motion,
        ] {
            for kind in [
                MouseKindDto::WheelUp,
                MouseKindDto::WheelDown,
                MouseKindDto::WheelLeft,
                MouseKindDto::WheelRight,
            ] {
                assert_eq!(
                    route_mouse(&hit, Some(7), Some(&modes(reporting)), alt, kind, None),
                    Route::TerminalReport,
                    "{kind:?} {reporting:?}"
                );
            }
        }
    }

    #[test]
    fn right_click_follows_reporting_and_alt_override() {
        let hit = Hit::PaneContent {
            pane: 7,
            col: 0,
            row: 0,
        };
        let right_click = (MouseKindDto::Down, Some(MouseButtonDto::Right));
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        // Reporting off: right-click is terminal-local (no fram menu, not forwarded).
        assert_eq!(
            route_mouse(
                &hit,
                Some(7),
                Some(&modes(MouseReporting::Off)),
                Mods::default(),
                right_click.0,
                right_click.1
            ),
            Route::TerminalLocal
        );
        // Reporting on: right-click belongs to the inner application.
        for reporting in [
            MouseReporting::Click,
            MouseReporting::Drag,
            MouseReporting::Motion,
        ] {
            assert_eq!(
                route_mouse(
                    &hit,
                    Some(7),
                    Some(&modes(reporting)),
                    Mods::default(),
                    right_click.0,
                    right_click.1
                ),
                Route::TerminalReport,
                "{reporting:?}"
            );
            // Alt override keeps right-click local even while reporting is enabled.
            assert_eq!(
                route_mouse(
                    &hit,
                    Some(7),
                    Some(&modes(reporting)),
                    alt,
                    right_click.0,
                    right_click.1
                ),
                Route::TerminalLocal,
                "alt {reporting:?}"
            );
        }
    }

    // Keep the test module referencing protocol types that participate in the matrix even if
    // the routing rules evolve.
    #[test]
    fn route_is_copy_and_comparable() {
        let route = Route::App;
        let copy = route;
        assert_eq!(route, copy);
        match route {
            Route::App | Route::TerminalReport | Route::TerminalLocal | Route::Ignore => {}
        }
        let _ = TabId::default();
        let _ = KeyChord {
            code: crate::protocol::KeyCodeDto::Unknown,
            mods: Mods::default(),
        };
    }
}
