//! Persistent layout and state model shared by server, protocol and client.

pub mod ids;
pub mod ops;
pub mod persist;
pub mod state;
pub mod view;

pub use ids::{FIRST_ID, IdGen, PaneId, TabId, WorkspaceId};
pub use state::{
    Axis, Dir, Edge, FLOATING_MIN_HEIGHT, FLOATING_MIN_WIDTH, FloatingPane, Pane, PersistedState,
    Pos, RATIO_EVEN, RATIO_MAX, RATIO_MIN, STARTUP_COMMAND_DELAY_MAX_MS, STARTUP_COMMAND_MAX_BYTES,
    STATE_SCHEMA_VERSION, SplitNode, SplitPath, StartupCommandError, Tab, Workspace,
    normalize_startup_command,
};
pub use view::{
    all_panes, pane_display_title, pane_title_custom, tab_custom_title, workspace_name,
};
