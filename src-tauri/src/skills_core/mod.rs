//! CC Switch Skills Core：库 + 在用名单控制面。
//!
//! 施工图：`docs/approved/design-skills-core.md`。

mod agent;
mod catalog;
mod cli;
mod git_source;
mod ops;
mod state;

pub(crate) use agent::parse_agents;
pub use cli::run_cli;
pub(crate) use ops::migrate_library;
pub use ops::{
    agents_add, agents_remove, doctor, doctor_json, follow_catalog, import_paths, install, open,
    preview_first_open, refresh_bundled_skills, save_local_draft, sync, uninstall, upgrade,
};
pub(crate) use state::load_state;
#[cfg(test)]
pub(crate) use state::marker_path;
pub use state::{
    CatalogRef, DoctorReport, FirstOpenPreview, LibrarySkill, NameConflict, Projection,
    SkillCandidate, DEFAULT_CATALOG_REPO,
};
