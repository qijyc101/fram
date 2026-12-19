//! Persistent layout and state model shared by server, protocol and client.

pub mod ids;
pub mod state;

pub use ids::{FIRST_ID, IdGen, PaneId, TabId, WorkspaceId};
pub use state::{
    Axis, Dir, Edge, FloatingPane, Pane, PersistedState, Pos, STATE_SCHEMA_VERSION, SplitNode, Tab,
    Workspace,
};
