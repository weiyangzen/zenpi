//! Zero-workbench `zenpi --solo` inline presentation shell (`ZPT-012`).
#![forbid(unsafe_code)]

pub mod btw;
pub mod runtime;
pub mod view;

pub use btw::{SoloBtwCard, SoloBtwCommand, parse_solo_btw_command};
pub use runtime::{SoloConfig, run_solo, run_solo_with_backend};
pub use view::{
    RewindEntry, SoloFooterData, SoloKeyAction, SoloShellState, ThreadChip, ThreadFocus,
    detect_git_branch_dirty,
};
