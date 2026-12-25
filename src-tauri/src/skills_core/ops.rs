use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::database::Database;
use crate::error::AppError;
use crate::services::skill::{skill_state_read_guard, skill_state_write_guard, SkillService};

use super::agent::{parse_agents, remove_dir_symlink, sanitize_skill_name, AgentToken};
use super::catalog::{load_catalog, CatalogSkill, LoadedCatalog};
use super::state::{
    clear_marker, load_state, marker_path, require_open, save_state, write_marker, CatalogRef,
    ControlState, DoctorReport, FirstOpenPreview, LibraryEntry, LibrarySkill, NameConflict,
    Projection, SkillCandidate,
};

pub fn preview_first_open(_db: &Database, agents: &[String]) -> Result<FirstOpenPreview, AppError> {
    if agents.is_empty() {
        return Ok(FirstOpenPreview {
            candidates: Vec::new(),
            conflicts: Vec::new(),
        });
    }
    let tokens = parse_agents(agents)?;
    let catalog = load_catalog()?;
    build_first_open_preview(&tokens, &catalog)
}

pub fn open(db: &Database, agents: &[String], skills: &[String]) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let prev = load_state(db)?;
    if prev.is_open() {
        return Err(AppError::InvalidInput("已开张，不能再次 open".into()));
    }
    if agents.is_empty() {
        return Err(AppError::InvalidInput(
            "open 至少需要一个 --agent / 在用 Agent".into(),
        ));
    }
    let tokens = parse_agents(agents)?;
    let catalog = load_catalog()?;
    let preview = build_first_open_preview(&tokens, &catalog)?;
    if !preview.conflicts.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "第一次确认遇到同名冲突: {}",
            preview
                .conflicts
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    let wanted: HashSet<&str> = skills.iter().map(String::as_str).collect();
    if skills
        .iter()
        .any(|name| !preview.candidates.iter().any(|c| c.name == *name))
    {
        return Err(AppError::InvalidInput(
            "open --skill 必须来自第一次候选".into(),
        ));
    }

    let selected: Vec<SkillCandidate> = preview
        .candidates
        .into_iter()
        .filter(|c| wanted.is_empty() || wanted.contains(c.name.as_str()))
        .collect();
    let selected = if wanted.is_empty() {
        Vec::new()
    } else {
        selected
    };

    let mut next = ControlState {
        in_use_agents: tokens.iter().map(|t| t.as_str().to_string()).collect(),
        follow_catalog: true,
        catalog_ref: CatalogRef {
            repo: catalog.repo.clone(),
            revision: catalog.revision.clone(),
        },
        library: Vec::new(),
    };

    let scan = scan_field_skills(&tokens)?;
    let claimed_field_links: HashSet<PathBuf> = selected
        .iter()
        .filter_map(|cand| scan.get(&cand.name))
        .flatten()
        .map(|(path, _)| path)
        .filter(|path| {
            fs::symlink_metadata(path)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let mut replaced_links: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = (|| {
        for cand in &selected {
            let src = resolve_open_source(cand, &scan, &catalog)?;
            ingest_skill(&src, &cand.name)?;
            let hash = content_hash(&library_skill_dir(&cand.name)?)?;
            next.library.push(LibraryEntry {
                name: cand.name.clone(),
                provenance: cand.provenance.clone(),
                content_hash: hash,
                catalog_revision: if cand.provenance == "catalog-managed" {
                    Some(catalog.revision.clone())
                } else {
                    None
                },
                source: if cand.provenance == "catalog-managed" {
                    installation_source(&cand.name, &catalog)?
                } else {
                    None
                },
                proof: Some(tree_proof(&library_skill_dir(&cand.name)?)?),
            });
        }
        project_all_with_claimed(
            &next,
            &claimed_field_links,
            &BTreeMap::new(),
            &mut replaced_links,
        )?;
        save_state(db, &next)?;
        write_marker(&next)?;
        Ok(())
    })();

    if let Err(err) = result {
        let _ = rollback_open(db, &selected, &replaced_links);
        return Err(err);
    }
    Ok(())
}

pub fn install(db: &Database, names: &[String]) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let catalog = load_catalog()?;
    let prior = ledger_hashes(&state);
    let mut snapshot = snapshot_library(&state)?;
    let result = (|| {
        for name in names {
            let name = sanitize_skill_name(name)?;
            let skill = catalog
                .get(&name)
                .ok_or_else(|| AppError::InvalidInput(format!("货架没有技能 {name}")))?;
            let src = catalog.materialize_source(skill)?;
            reject_local_draft_overwrite(&state, &name, &src)?;
            let new = !library_skill_dir(&name)?.exists();
            ingest_skill(&src, &name)?;
            if new {
                snapshot.created.push(name.clone());
            }
            let hash = content_hash(&library_skill_dir(&name)?)?;
            let proof = tree_proof(&library_skill_dir(&name)?)?;
            let source = catalog_source(skill, &catalog)?;
            upsert_library(
                &mut state,
                LibraryEntry {
                    name,
                    provenance: "catalog-managed".into(),
                    content_hash: hash,
                    catalog_revision: Some(catalog.revision.clone()),
                    source: Some(source),
                    proof: Some(proof),
                },
            );
        }
        state.catalog_ref = CatalogRef {
            repo: catalog.repo.clone(),
            revision: catalog.revision.clone(),
        };
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result
}

pub fn uninstall(db: &Database, names: &[String]) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let state = require_open(db)?;
    let names = names
        .iter()
        .map(|name| sanitize_skill_name(name))
        .collect::<Result<HashSet<_>, _>>()?;
    let library = library_root()?;
    let agents = parse_agents(&state.in_use_agents)?;
    let roots = agents
        .iter()
        .map(|agent| agent.projection_root())
        .collect::<Result<Vec<_>, _>>()?;
    for root in &roots {
        if root.is_symlink() || SkillService::paths_overlap(root, &library) {
            return Err(AppError::InvalidInput(format!(
                "投影目录不安全: {}",
                root.display()
            )));
        }
    }
    // (projection path, library dir, whether the projection is a real copy)
    let mut projections = Vec::new();
    // Validate the whole batch before touching even the first projection. A stale
    // UI selection or a CLI argument is not proof that Core owns a directory.
    for name in &names {
        let entry = state
            .library
            .iter()
            .find(|s| s.name == *name)
            .ok_or_else(|| AppError::InvalidInput(format!("库里没有 {name}")))?;
        let dir = library.join(name);
        if library.is_symlink()
            || dir.is_symlink()
            || !dir.join("SKILL.md").is_file()
            || content_hash(&dir)? != entry.content_hash
        {
            return Err(AppError::InvalidInput(format!(
                "技能副本缺失或已变更，拒绝卸载: {name}"
            )));
        }
        for (agent, root) in agents.iter().zip(&roots) {
            let link = root.join(name);
            if agent.requires_copy_projection() {
                if link.symlink_metadata().is_err() {
                    continue;
                }
                if !is_real_directory(&link) || content_hash(&link)? != entry.content_hash {
                    return Err(AppError::InvalidInput(format!(
                        "非受管投影，拒绝卸载: {}",
                        link.display()
                    )));
                }
                projections.push((link, dir.clone(), true));
                continue;
            }
            match fs::read_link(&link) {
                Ok(target) if target == dir => projections.push((link, target, false)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => {
                    return Err(AppError::InvalidInput(format!(
                        "非受管投影，拒绝卸载: {}",
                        link.display()
                    )))
                }
            }
        }
    }

    // Stage removals on the same filesystem. Reprojecting the entire library
    // here would overwrite unrelated links, including during a failed batch.
    let staging = tempfile::tempdir_in(&library).map_err(|e| AppError::io(&library, e))?;
    let mut moved = Vec::new();
    let mut detached = 0;
    let mut next = state.clone();
    next.library.retain(|s| !names.contains(&s.name));
    let result = (|| {
        for (path, target, copy) in &projections {
            if *copy {
                if !is_real_directory(path) || content_hash(path)? != content_hash(target)? {
                    return Err(AppError::InvalidInput(format!(
                        "投影已变更: {}",
                        path.display()
                    )));
                }
                fs::remove_dir_all(path).map_err(|e| AppError::io(path, e))?;
            } else {
                if fs::read_link(path).as_ref().ok() != Some(target) {
                    return Err(AppError::InvalidInput(format!(
                        "投影已变更: {}",
                        path.display()
                    )));
                }
                remove_dir_symlink(path)?;
            }
            detached += 1;
        }
        for name in names {
            let dir = library.join(&name);
            let backup = staging.path().join(name);
            fs::rename(&dir, &backup).map_err(|e| AppError::io(&dir, e))?;
            moved.push((dir, backup));
        }
        save_state(db, &next)?;
        write_marker(&next)
    })();
    if let Err(error) = result {
        let backup_root = staging.keep();
        let mut failures = Vec::new();
        for (dir, backup) in moved.into_iter().rev() {
            if let Err(e) = fs::rename(&backup, &dir) {
                failures.push(format!("{}: {e}", backup.display()));
            }
        }
        for (path, target, copy) in &projections[..detached] {
            let restored = if *copy {
                copy_dir(target, path)
            } else {
                symlink_dir(target, path)
            };
            if let Err(e) = restored {
                failures.push(e.to_string());
            }
        }
        if let Err(e) = save_state(db, &state) {
            failures.push(e.to_string());
        }
        if !failures.is_empty() {
            return Err(AppError::Message(format!(
                "{error}; 回滚失败，备份保留于 {}: {}",
                backup_root.display(),
                failures.join(", ")
            )));
        }
        fs::remove_dir(&backup_root).map_err(|e| AppError::io(&backup_root, e))?;
        return Err(error);
    }
    Ok(())
}

pub fn import_paths(db: &Database, paths: &[PathBuf]) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let mut archives = Vec::new();
    let mut sources = Vec::new();
    for path in paths {
        if path.is_file()
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("skill")
            })
        {
            let (temp, entries) = SkillService::prepare_zip_import(path)
                .map_err(|err| AppError::Message(err.to_string()))?;
            archives.push(temp);
            for entry in entries {
                sources.push((sanitize_skill_name(&entry.name)?, entry.directory));
            }
        } else {
            let name = sanitize_skill_name(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| AppError::InvalidInput("导入路径无效".into()))?,
            )?;
            sources.push((name, path.clone()));
        }
    }

    // An import is one batch of new drafts. Unlike the old ZIP installer, do
    // not silently skip a name, overwrite a draft or adopt a foreign projection.
    let mut names: HashSet<_> = state
        .library
        .iter()
        .map(|entry| entry.name.to_lowercase())
        .collect();
    let agents = parse_agents(&state.in_use_agents)?;
    let mut fields = Vec::new();
    let library = library_root()?;
    for (name, path) in &sources {
        if !path.join("SKILL.md").is_file() {
            return Err(AppError::InvalidInput(format!(
                "导入路径缺少 SKILL.md: {}",
                path.display()
            )));
        }
        let dest = library.join(name);
        // A caller may explicitly re-import the exact old library folder after
        // closing Core. Never infer membership just because that folder exists.
        if !names.insert(name.to_lowercase())
            || (path != &dest
                && (dest.symlink_metadata().is_ok() || SkillService::paths_overlap(path, &library)))
            || dest.is_symlink()
        {
            return Err(AppError::InvalidInput(format!("技能目录冲突: {name}")));
        }
        for agent in &agents {
            let root = agent.projection_root()?;
            let projection = root.join(name);
            if projection == *path && !root.is_symlink() {
                fields.push(projection);
                continue;
            }
            if root.is_symlink() || projection.symlink_metadata().is_ok() {
                return Err(AppError::InvalidInput(format!(
                    "投影目标已被占用: {}/{name}",
                    agent.as_str()
                )));
            }
        }
    }
    let prior = ledger_hashes(&state);
    let mut snapshot = snapshot_library(&state)?;
    let result = (|| {
        for (name, path) in sources {
            ingest_skill(&path, &name)?;
            let dest = library.join(&name);
            if path != dest {
                snapshot.created.push(name.clone());
            }
            let hash = content_hash(&dest)?;
            upsert_library(
                &mut state,
                LibraryEntry {
                    name,
                    provenance: "local-draft".into(),
                    content_hash: hash,
                    catalog_revision: None,
                    source: None,
                    proof: Some(tree_proof(&dest)?),
                },
            );
        }
        // A selected field directory is also a projection target. Preserve the
        // original (including ignored files) until every agent has succeeded.
        for field in fields {
            let root = field
                .parent()
                .expect("field is a child of a projection root");
            let temp = tempfile::tempdir_in(root).map_err(|e| AppError::io(root, e))?;
            fs::rename(&field, temp.path().join("original"))
                .map_err(|e| AppError::io(&field, e))?;
            snapshot.fields.push((field, temp));
        }
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result
}

pub fn agents_add(db: &Database, token: &str) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let parsed = AgentToken::parse(token)?;
    if state.in_use_agents.iter().any(|a| a == parsed.as_str()) {
        return Ok(());
    }
    let snapshot = snapshot_library(&state)?;
    let result = (|| {
        state.in_use_agents.push(parsed.as_str().to_string());
        project_all(&state)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result
}

pub fn agents_remove(db: &Database, token: &str) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let parsed = AgentToken::parse(token)?;
    state.in_use_agents.retain(|a| a != parsed.as_str());
    if state.in_use_agents.is_empty() {
        let closed = ControlState::closed();
        save_state(db, &closed)?;
        clear_marker()?;
        return Ok(());
    }
    save_state(db, &state)?;
    write_marker(&state)?;
    Ok(())
}

pub fn follow_catalog(db: &Database, on: bool) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    state.follow_catalog = on;
    save_state(db, &state)?;
    write_marker(&state)?;
    Ok(())
}

pub fn sync(db: &Database, check: bool) -> Result<DoctorReport, AppError> {
    if check {
        return doctor(db);
    }
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let catalog = load_catalog()?;
    let prior = ledger_hashes(&state);
    let snapshot = snapshot_library(&state)?;
    let result: Result<(), AppError> = (|| {
        if state.follow_catalog {
            prune_retired_catalog_skills(&mut state, &catalog)?;
            apply_catalog_updates(&mut state, &catalog, None)?;
        }
        state.catalog_ref.repo = catalog.repo.clone();
        if state.follow_catalog {
            state.catalog_ref.revision = catalog.revision.clone();
        }
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result?;
    doctor(db)
}

pub fn upgrade(db: &Database, name: Option<String>) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let catalog = load_catalog()?;
    let prior = ledger_hashes(&state);
    let snapshot = snapshot_library(&state)?;
    let result = (|| {
        apply_catalog_updates(&mut state, &catalog, name.as_deref())?;
        state.catalog_ref.repo = catalog.repo.clone();
        state.catalog_ref.revision = catalog.revision.clone();
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result
}

/// Refresh installed bundled skills whose local library copy has not been modified by the user.
pub fn refresh_bundled_skills(
    db: &Database,
    bundled_dirs: &[(String, PathBuf)],
) -> Result<usize, AppError> {
    if bundled_dirs.is_empty() {
        return Ok(0);
    }
    let _guard = skill_state_write_guard();
    let mut state = load_state(db)?;
    if !state.is_open() {
        return Ok(0);
    }

    let bundled_by_lower: std::collections::HashMap<String, &PathBuf> = bundled_dirs
        .iter()
        .map(|(name, dir)| (name.to_lowercase(), dir))
        .collect();

    let mut to_refresh: Vec<(String, PathBuf)> = Vec::new();
    for entry in &state.library {
        let Some(src_dir) = bundled_by_lower.get(&entry.name.to_lowercase()) else {
            continue;
        };
        if !src_dir.join("SKILL.md").is_file() {
            continue;
        }
        let src_hash = content_hash(src_dir)?;
        let dir = library_skill_dir(&entry.name)?;
        if dir.exists() {
            let disk_hash = content_hash(&dir)?;
            // Preserve user hand-edits in the library copy.
            if disk_hash != entry.content_hash {
                continue;
            }
            if src_hash == entry.content_hash {
                continue;
            }
        }
        to_refresh.push((entry.name.clone(), (*src_dir).clone()));
    }
    if to_refresh.is_empty() {
        return Ok(0);
    }

    let prior = ledger_hashes(&state);
    let snapshot = snapshot_library(&state)?;
    let result: Result<(), AppError> = (|| {
        for (name, src_dir) in &to_refresh {
            ingest_skill(src_dir, name)?;
            let dir = library_skill_dir(name)?;
            let hash = content_hash(&dir)?;
            let proof = tree_proof(&dir)?;
            if let Some(slot) = state.library.iter_mut().find(|s| s.name == *name) {
                slot.content_hash = hash;
                slot.proof = Some(proof);
            }
        }
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        restore_snapshot(db, snapshot)?;
    }
    result?;
    Ok(to_refresh.len())
}

pub fn save_local_draft(db: &Database, name: &str, body: &str) -> Result<(), AppError> {
    let _guard = skill_state_write_guard();
    let mut state = require_open(db)?;
    let entry = state
        .library
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| AppError::InvalidInput(format!("库里没有 {name}")))?
        .clone();
    if entry.provenance != "local-draft" {
        return Err(AppError::InvalidInput(
            "catalog-managed 只读，不能走 local-draft 存盘".into(),
        ));
    }
    let dir = library_skill_dir(name)?;
    let skill_md = dir.join("SKILL.md");
    let backup = fs::read(&skill_md).map_err(|e| AppError::io(&skill_md, e))?;
    let prior = ledger_hashes(&state);
    let snapshot = snapshot_library(&state)?;
    let result = (|| {
        fs::write(
            &skill_md,
            format!("---\nname: {name}\ndescription: {body}\n---\n{body}\n"),
        )
        .map_err(|e| AppError::io(&skill_md, e))?;
        let hash = content_hash(&dir)?;
        if let Some(slot) = state.library.iter_mut().find(|s| s.name == name) {
            slot.content_hash = hash;
            slot.proof = Some(tree_proof(&dir)?);
        }
        project_all_with_prior(&state, &prior)?;
        save_state(db, &state)?;
        write_marker(&state)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::write(&skill_md, backup);
        restore_snapshot(db, snapshot)?;
    }
    result
}

pub fn doctor(db: &Database) -> Result<DoctorReport, AppError> {
    let state = load_state(db)?;
    let catalog = load_catalog().unwrap_or_else(|_| LoadedCatalog::empty());
    let open = state.is_open();
    let library = if open {
        state
            .library
            .iter()
            .map(|s| LibrarySkill {
                name: s.name.clone(),
                provenance: s.provenance.clone(),
                behind_catalog: is_behind(s, &catalog),
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut projections = Vec::new();
    let mut foreign = Vec::new();
    let mut broken = Vec::new();
    let mut duplicate = Vec::new();
    if open {
        inspect_runtime(
            &state,
            &mut projections,
            &mut foreign,
            &mut broken,
            &mut duplicate,
        )?;
    }

    // The marker only tells legacy writers to skip their home-directory writes.
    // It is derived state, not discover → quiesce → verify-stopped evidence.
    // Production evidence can be scoped into a report by SkillService without
    // changing this legacy doctor JSON contract or persisting a second writer state.
    let legacy_writers_stopped = Vec::new();

    Ok(DoctorReport {
        schema: 1,
        open,
        follow_catalog: if open { state.follow_catalog } else { true },
        catalog_ref: if open {
            state.catalog_ref
        } else {
            CatalogRef {
                repo: catalog.repo,
                revision: catalog.revision,
            }
        },
        in_use_agents: if open {
            state.in_use_agents
        } else {
            Vec::new()
        },
        library,
        projections,
        foreign,
        broken,
        duplicate,
        legacy_writers_stopped,
        reload: Vec::new(),
    })
}

pub fn doctor_json(db: &Database) -> Result<String, AppError> {
    let report = doctor(db)?;
    serde_json::to_string_pretty(&report).map_err(|e| AppError::JsonSerialize { source: e })
}

/// Adapt the real skills_core_v1 ledger to portable-profile-v1. This is a
/// read-only projection: no catalog discovery, directory creation or Git fetch.
pub fn export_portable_profile(
    db: &Database,
    frozen_catalogs: &[crate::platform::profile::FrozenCatalog],
) -> Result<crate::platform::profile::PortableProfile, AppError> {
    let _guard = skill_state_read_guard();
    let state = load_state(db)?;
    let mut members = Vec::with_capacity(state.library.len());
    for entry in &state.library {
        let actual_proof = tree_proof(&library_skill_dir(&entry.name)?)?;
        if entry
            .proof
            .as_deref()
            .is_some_and(|proof| proof != actual_proof.as_str())
        {
            return Err(AppError::Conflict(format!(
                "库副本已偏离安装时证明: {}",
                entry.name
            )));
        }
        members.push(crate::platform::profile::SkillsStateMember {
            name: entry.name.clone(),
            provenance: entry.provenance.clone(),
            catalog_revision: entry.catalog_revision.clone(),
            digest: actual_proof,
            source: entry.source.clone(),
        });
    }
    let snapshot = crate::platform::profile::SkillsStateSnapshot {
        catalog: crate::platform::profile::CatalogRef {
            repo: state.catalog_ref.repo,
            revision: state.catalog_ref.revision,
        },
        follow_catalog: state.follow_catalog,
        members,
    };
    crate::platform::profile::build_profile_with_catalogs(&snapshot, frozen_catalogs)
        .map_err(|error| AppError::InvalidInput(error.to_string()))
}

/// Canonical semantic Core state used by the platform prestate proof. Missing
/// and explicitly closed legacy JSON therefore have the same meaning.
pub fn portable_state(db: &Database) -> Result<ControlState, AppError> {
    let _guard = skill_state_read_guard();
    load_state(db)
}

/// Check the merged managed target state without consulting the live catalog.
/// Profile members must match exactly; retained drafts/managed members and their
/// projections are verified rather than required to disappear.
pub fn portable_profile_matches(
    db: &Database,
    plan: &crate::platform::profile::PortablePlan,
) -> Result<bool, AppError> {
    plan.validate()
        .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    let _guard = skill_state_read_guard();
    let state = load_state(db)?;
    if plan
        .targets
        .iter()
        .any(|target| !state.in_use_agents.contains(&target.agent))
        || state.follow_catalog != plan.profile.follow_catalog
        || state.catalog_ref.repo != plan.profile.catalog.repo
        || state.catalog_ref.revision != plan.profile.catalog.revision
    {
        return Ok(false);
    }
    let library = library_root()?;
    for entry in &state.library {
        let dir = library.join(&entry.name);
        if !is_real_directory(&dir)
            || content_hash(&dir)? != entry.content_hash
            || entry.proof.as_deref() != Some(tree_proof(&dir)?.as_str())
        {
            return Ok(false);
        }
        for agent in &state.in_use_agents {
            let token = AgentToken::parse(agent)?;
            if !projection_matches(token, &token.projection_root()?.join(&entry.name), &dir)? {
                return Ok(false);
            }
        }
    }
    for member in &plan.profile.members {
        let Some(entry) = state.library.iter().find(|entry| entry.name == member.name) else {
            return Ok(false);
        };
        if entry.provenance != "catalog-managed"
            || entry.catalog_revision.as_deref() != Some(member.catalog_revision.as_str())
            || entry.source.as_ref() != Some(&member.source)
            || entry.proof.as_deref() != Some(member.digest.as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[derive(Debug, Clone, Default)]
pub struct PortableRollbackLayout {
    pub library_root_existed: bool,
    pub projection_roots_existed: BTreeMap<String, bool>,
}

/// Validate a merge without writing. Existing workset members and projections
/// must be clean and Core-owned. A profile member may already exist only with
/// the exact catalog provenance, source, revision and proof; this operation is a
/// restore/merge, never an upgrade or draft adoption.
pub fn validate_portable_profile_restore(
    db: &Database,
    plan: &crate::platform::profile::PortablePlan,
) -> Result<(), AppError> {
    plan.validate()
        .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    let _guard = skill_state_read_guard();
    let previous = load_state(db)?;
    validate_restore_prestate(&previous, plan)
}

fn validate_restore_prestate(
    previous: &ControlState,
    plan: &crate::platform::profile::PortablePlan,
) -> Result<(), AppError> {
    let library = library_root()?;
    if library.is_symlink() {
        return Err(AppError::Conflict("Skills SSOT 不得是 symlink".into()));
    }
    validate_restore_marker(previous)?;
    for entry in &previous.library {
        let dir = library.join(&entry.name);
        if !is_real_directory(&dir) {
            return Err(AppError::Conflict(format!(
                "库副本缺失或类型不安全: {}",
                entry.name
            )));
        }
        if content_hash(&dir)? != entry.content_hash {
            return Err(AppError::Conflict(format!("库副本已改脏: {}", entry.name)));
        }
        let proof = tree_proof(&dir)?;
        if entry.proof.as_deref() != Some(proof.as_str()) {
            return Err(AppError::Conflict(format!(
                "库副本证明缺失或已偏离: {}",
                entry.name
            )));
        }
    }
    for agent in &previous.in_use_agents {
        let token = AgentToken::parse(agent)?;
        let root = token.projection_root()?;
        if root.is_symlink() {
            return Err(AppError::Conflict(format!(
                "投影根是外来 symlink: {}",
                root.display()
            )));
        }
        for entry in &previous.library {
            let dest = root.join(&entry.name);
            if !projection_matches(token, &dest, &library.join(&entry.name))? {
                return Err(AppError::Conflict(format!(
                    "已有投影缺失或非 Core 所有: {agent}/{}",
                    entry.name
                )));
            }
        }
    }

    let agents = merged_agents(previous, plan);
    for member in &plan.profile.members {
        if let Some(existing) = previous
            .library
            .iter()
            .find(|entry| entry.name == member.name)
        {
            if existing.provenance != "catalog-managed"
                || existing.catalog_revision.as_deref() != Some(member.catalog_revision.as_str())
                || existing.source.as_ref() != Some(&member.source)
                || existing.proof.as_deref() != Some(member.digest.as_str())
            {
                return Err(AppError::Conflict(format!(
                    "同名成员的 provenance/source/proof 不同，拒绝覆盖: {}",
                    member.name
                )));
            }
        } else if library.join(&member.name).symlink_metadata().is_ok() {
            return Err(AppError::Conflict(format!(
                "外来库目录已占用: {}",
                member.name
            )));
        }
    }
    for agent in &agents {
        let token = AgentToken::parse(agent)?;
        let root = token.projection_root()?;
        if root.is_symlink() {
            return Err(AppError::Conflict(format!(
                "投影根是外来 symlink: {}",
                root.display()
            )));
        }
        let was_selected = previous.in_use_agents.contains(agent);
        for entry in &previous.library {
            if !was_selected && root.join(&entry.name).symlink_metadata().is_ok() {
                return Err(AppError::Conflict(format!(
                    "新 Agent 投影已占用: {agent}/{}",
                    entry.name
                )));
            }
        }
        for member in &plan.profile.members {
            let existed = previous
                .library
                .iter()
                .any(|entry| entry.name == member.name && previous.in_use_agents.contains(agent));
            if !existed && root.join(&member.name).symlink_metadata().is_ok() {
                return Err(AppError::Conflict(format!(
                    "外来投影已占用: {agent}/{}",
                    member.name
                )));
            }
        }
    }
    for target in &plan.targets {
        let token = AgentToken::parse(&target.agent)?;
        if token.projection_root()?.as_path() != Path::new(&target.path) {
            return Err(AppError::Conflict(format!(
                "Agent adapter 路径已变化: {}",
                target.agent
            )));
        }
    }
    Ok(())
}

fn validate_restore_marker(previous: &ControlState) -> Result<(), AppError> {
    let bytes = match fs::read(marker_path()) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(AppError::io(marker_path(), error)),
    };
    if !previous.is_open() {
        return Err(AppError::Conflict(
            "closed Core 存在 stale marker，拒绝接管".into(),
        ));
    }
    let marker: super::state::MarkerFile = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Conflict("Skills marker 损坏".into()))?;
    if marker.schema != 1
        || marker.owner != "cc-switch"
        || marker.catalog_ref.repo != previous.catalog_ref.repo
        || marker.catalog_ref.revision != previous.catalog_ref.revision
        || marker.in_use_agents != previous.in_use_agents
        || marker.follow_catalog != previous.follow_catalog
    {
        return Err(AppError::Conflict("Skills marker 与既有账本不一致".into()));
    }
    Ok(())
}

fn merged_agents(
    previous: &ControlState,
    plan: &crate::platform::profile::PortablePlan,
) -> Vec<String> {
    let mut agents = previous.in_use_agents.clone();
    for target in &plan.targets {
        if !agents.contains(&target.agent) {
            agents.push(target.agent.clone());
        }
    }
    agents.sort();
    agents.dedup();
    agents
}

fn is_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
}

fn same_library_entry(left: &LibraryEntry, right: &LibraryEntry) -> bool {
    serde_json::to_value(left).ok() == serde_json::to_value(right).ok()
}

/// Merge a portable profile through the existing Core library, projection,
/// ledger and marker writers. Members outside the profile remain untouched;
/// all newly created members/projections are one all-or-nothing batch.
pub fn restore_portable_profile(
    db: &Database,
    plan: &crate::platform::profile::PortablePlan,
    packages: &BTreeMap<String, PathBuf>,
) -> Result<(), AppError> {
    plan.validate()
        .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    let _guard = skill_state_write_guard();
    let previous = load_state(db)?;
    validate_restore_prestate(&previous, plan)?;
    for member in &plan.profile.members {
        let source = packages.get(&member.name).ok_or_else(|| {
            AppError::InvalidInput(format!("package_unavailable: {}", member.name))
        })?;
        if tree_proof(source)? != member.digest {
            return Err(AppError::Conflict(format!(
                "离线包证明不匹配: {}",
                member.name
            )));
        }
    }

    let mut next = previous.clone();
    next.in_use_agents = merged_agents(&previous, plan);
    next.follow_catalog = plan.profile.follow_catalog;
    next.catalog_ref = CatalogRef {
        repo: plan.profile.catalog.repo.clone(),
        revision: plan.profile.catalog.revision.clone(),
    };
    let mut created = Vec::new();
    let result = (|| {
        for member in &plan.profile.members {
            if previous
                .library
                .iter()
                .any(|entry| entry.name == member.name)
            {
                continue;
            }
            let source = packages.get(&member.name).expect("validated package");
            ingest_skill(source, &member.name)?;
            created.push(member.name.clone());
            crate::platform::transaction::test_failpoint("profile_first_publish");
            if crate::platform::transaction::test_error("profile_after_first_publish") {
                return Err(AppError::Message(
                    "injected profile ordinary failure".into(),
                ));
            }
            let dir = library_skill_dir(&member.name)?;
            next.library.push(LibraryEntry {
                name: member.name.clone(),
                provenance: "catalog-managed".into(),
                content_hash: content_hash(&dir)?,
                catalog_revision: Some(member.catalog_revision.clone()),
                source: Some(member.source.clone()),
                proof: Some(tree_proof(&dir)?),
            });
        }
        project_all(&next)?;
        save_state(db, &next)?;
        write_marker(&next)
    })();
    if let Err(error) = result {
        rollback_partial_profile(db, &previous, &next, &created, plan).map_err(|rollback| {
            AppError::Message(format!("{error}; profile rollback failed: {rollback}"))
        })?;
        return Err(error);
    }
    Ok(())
}

/// Roll back only artifacts that this merge could have created. Retained
/// members, their projections and unrelated foreign files are never removed.
/// Every step is retry-safe after SIGKILL; foreign replacements fail closed.
pub fn rollback_portable_profile(
    db: &Database,
    plan: &crate::platform::profile::PortablePlan,
    layout: &PortableRollbackLayout,
    previous_state: &serde_json::Value,
) -> Result<(), AppError> {
    plan.validate()
        .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    let _guard = skill_state_write_guard();
    let previous_state: ControlState = serde_json::from_value(previous_state.clone())
        .map_err(|_| AppError::Conflict("原 Core 账本备份损坏".into()))?;
    let previous = &previous_state;
    let current = load_state(db)?;
    let agents = merged_agents(previous, plan);
    if current
        .in_use_agents
        .iter()
        .any(|agent| !agents.contains(agent))
        || current.library.iter().any(|entry| {
            !previous.library.iter().any(|old| old.name == entry.name)
                && !plan
                    .profile
                    .members
                    .iter()
                    .any(|member| member.name == entry.name)
        })
    {
        return Err(AppError::Conflict(
            "Core 已偏离 operation-pinned merge，拒绝自动回滚".into(),
        ));
    }
    for entry in &current.library {
        if let Some(original) = previous
            .library
            .iter()
            .find(|original| original.name == entry.name)
        {
            if !same_library_entry(entry, original) {
                return Err(AppError::Conflict(format!(
                    "原账本成员已被外部修改: {}",
                    entry.name
                )));
            }
        } else if let Some(member) = plan
            .profile
            .members
            .iter()
            .find(|member| member.name == entry.name)
        {
            if entry.provenance != "catalog-managed"
                || entry.catalog_revision.as_deref() != Some(member.catalog_revision.as_str())
                || entry.source.as_ref() != Some(&member.source)
                || entry.proof.as_deref() != Some(member.digest.as_str())
            {
                return Err(AppError::Conflict(format!(
                    "新账本成员已偏离批准身份: {}",
                    entry.name
                )));
            }
        }
    }
    let library = library_root()?;
    for entry in &previous.library {
        let dir = library.join(&entry.name);
        if !is_real_directory(&dir)
            || content_hash(&dir)? != entry.content_hash
            || entry.proof.as_deref() != Some(tree_proof(&dir)?.as_str())
        {
            return Err(AppError::Conflict(format!(
                "原工作集副本已偏离: {}",
                entry.name
            )));
        }
    }
    for member in &plan.profile.members {
        if previous
            .library
            .iter()
            .any(|entry| entry.name == member.name)
        {
            continue;
        }
        let dir = library.join(&member.name);
        if dir.symlink_metadata().is_ok()
            && (!is_real_directory(&dir) || tree_proof(&dir)? != member.digest)
        {
            return Err(AppError::Conflict(format!(
                "新库副本已偏离批准证明: {}",
                member.name
            )));
        }
    }

    // Remove only projections absent from the original (agent, member) matrix.
    for agent in &agents {
        let token = AgentToken::parse(agent)?;
        let root = token.projection_root()?;
        let copy = token.requires_copy_projection();
        let mut names = previous
            .library
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>();
        names.extend(
            plan.profile
                .members
                .iter()
                .map(|member| member.name.clone()),
        );
        names.sort();
        names.dedup();
        for name in names {
            let originally_projected = previous.in_use_agents.contains(agent)
                && previous.library.iter().any(|entry| entry.name == name);
            let link = root.join(&name);
            let dir = library.join(&name);
            if copy {
                if originally_projected {
                    match fs::symlink_metadata(&link) {
                        Ok(metadata) if is_real_directory(&link) && metadata.is_dir() => {
                            if content_hash(&link)? != content_hash(&dir)? {
                                return Err(AppError::Conflict(format!(
                                    "原投影已被外来目录替换: {}",
                                    link.display()
                                )));
                            }
                        }
                        Ok(_) => {
                            return Err(AppError::Conflict(format!(
                                "原投影已被外来文件替换: {}",
                                link.display()
                            )))
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            copy_dir(&dir, &link)?;
                        }
                        Err(error) => return Err(AppError::io(&link, error)),
                    }
                } else if link.symlink_metadata().is_ok() {
                    if !is_real_directory(&link) || content_hash(&link)? != content_hash(&dir)? {
                        return Err(AppError::Conflict(format!(
                            "新投影已被外来文件替换: {}",
                            link.display()
                        )));
                    }
                    fs::remove_dir_all(&link).map_err(|error| AppError::io(&link, error))?;
                    crate::platform::transaction::test_failpoint("rollback_first_remove");
                }
                continue;
            }
            if originally_projected {
                match fs::symlink_metadata(&link) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        if fs::read_link(&link).ok().as_ref() != Some(&dir) {
                            return Err(AppError::Conflict(format!(
                                "原投影已被外来链接替换: {}",
                                link.display()
                            )));
                        }
                    }
                    Ok(_) => {
                        return Err(AppError::Conflict(format!(
                            "原投影已被外来文件替换: {}",
                            link.display()
                        )))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        symlink_dir(&dir, &link)?;
                    }
                    Err(error) => return Err(AppError::io(&link, error)),
                }
            } else if link.symlink_metadata().is_ok() {
                if fs::read_link(&link).ok().as_ref() != Some(&dir) {
                    return Err(AppError::Conflict(format!(
                        "新投影已被外来文件替换: {}",
                        link.display()
                    )));
                }
                remove_dir_symlink(&link)?;
                crate::platform::transaction::test_failpoint("rollback_first_remove");
            }
        }
    }
    for member in &plan.profile.members {
        if previous
            .library
            .iter()
            .any(|entry| entry.name == member.name)
        {
            continue;
        }
        let dir = library.join(&member.name);
        if dir.symlink_metadata().is_ok() {
            fs::remove_dir_all(&dir).map_err(|error| AppError::io(&dir, error))?;
        }
    }
    save_state(db, previous)?;
    if previous.is_open() {
        write_marker(previous)?;
    } else {
        clear_marker()?;
    }
    if !layout.library_root_existed
        && library.is_dir()
        && fs::read_dir(&library)
            .map_err(|error| AppError::io(&library, error))?
            .next()
            .is_none()
    {
        fs::remove_dir(&library).map_err(|error| AppError::io(&library, error))?;
    }
    for agent in &agents {
        if layout.projection_roots_existed.get(agent) == Some(&false) {
            let root = AgentToken::parse(agent)?.projection_root()?;
            if root.is_dir()
                && fs::read_dir(&root)
                    .map_err(|error| AppError::io(&root, error))?
                    .next()
                    .is_none()
            {
                fs::remove_dir(&root).map_err(|error| AppError::io(&root, error))?;
            }
        }
    }
    Ok(())
}

fn rollback_partial_profile(
    db: &Database,
    previous: &ControlState,
    attempted: &ControlState,
    created: &[String],
    plan: &crate::platform::profile::PortablePlan,
) -> Result<(), AppError> {
    let library = library_root()?;
    let mut names = attempted
        .library
        .iter()
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for agent in &attempted.in_use_agents {
        let token = AgentToken::parse(agent)?;
        let root = token.projection_root()?;
        for name in &names {
            let was_original = previous.in_use_agents.contains(agent)
                && previous.library.iter().any(|entry| &entry.name == name);
            if was_original {
                continue;
            }
            let link = root.join(name);
            let dir = library.join(name);
            if token.requires_copy_projection() {
                if is_real_directory(&link)
                    && is_real_directory(&dir)
                    && content_hash(&link)? == content_hash(&dir)?
                {
                    fs::remove_dir_all(&link).map_err(|error| AppError::io(&link, error))?;
                }
            } else if fs::read_link(&link).ok().as_ref() == Some(&dir) {
                remove_dir_symlink(&link)?;
            }
        }
    }
    for name in created {
        let dir = library.join(name);
        if dir.symlink_metadata().is_ok() {
            let approved = plan
                .profile
                .members
                .iter()
                .find(|member| &member.name == name)
                .ok_or_else(|| AppError::Conflict(format!("回滚成员不在批准计划中: {name}")))?;
            if !is_real_directory(&dir) || tree_proof(&dir)? != approved.digest {
                return Err(AppError::Conflict(format!(
                    "新建库副本已偏离批准证明，拒绝删除: {}",
                    dir.display()
                )));
            }
            fs::remove_dir_all(&dir).map_err(|error| AppError::io(&dir, error))?;
        }
    }
    save_state(db, previous)?;
    if previous.is_open() {
        write_marker(previous)
    } else {
        clear_marker()
    }
}

fn build_first_open_preview(
    tokens: &[AgentToken],
    catalog: &LoadedCatalog,
) -> Result<FirstOpenPreview, AppError> {
    let field = scan_field_skills(tokens)?;
    let mut conflicts = Vec::new();
    let mut candidates = Vec::new();

    if field.is_empty() {
        for skill in catalog.recommended() {
            let Ok(name) = sanitize_skill_name(&skill.name) else {
                continue;
            };
            let src = catalog.source_dir(skill).ok();
            candidates.push(SkillCandidate {
                name,
                provenance: "catalog-managed".into(),
                description: src.as_deref().map(skill_description).unwrap_or_default(),
            });
        }
        return Ok(FirstOpenPreview {
            candidates,
            conflicts,
        });
    }

    for (name, hashes) in &field {
        let unique: HashSet<&String> = hashes.iter().map(|(_, h)| h).collect();
        if unique.len() > 1 {
            conflicts.push(NameConflict { name: name.clone() });
            continue;
        }
        let src = hashes.first().map(|(p, _)| p.as_path());
        candidates.push(SkillCandidate {
            name: name.clone(),
            provenance: "local-draft".into(),
            description: src.map(skill_description).unwrap_or_default(),
        });
    }
    Ok(FirstOpenPreview {
        candidates,
        conflicts,
    })
}

fn scan_field_skills(
    tokens: &[AgentToken],
) -> Result<BTreeMap<String, Vec<(PathBuf, String)>>, AppError> {
    let mut found: BTreeMap<String, Vec<(PathBuf, String)>> = BTreeMap::new();
    for token in tokens {
        for root in scan_roots(*token)? {
            if !root.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&root).map_err(|e| AppError::io(&root, e))? {
                let entry = entry.map_err(|e| AppError::io(&root, e))?;
                let path = entry.path();
                if !path.join("SKILL.md").is_file() {
                    continue;
                }
                if is_codeg_store_skill(&path) {
                    continue;
                }
                let raw_name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                let Ok(name) = sanitize_skill_name(raw_name) else {
                    continue;
                };
                let hash = content_hash(&path)?;
                found.entry(name).or_default().push((path, hash));
            }
        }
    }
    Ok(found)
}

fn is_codeg_store_skill(path: &Path) -> bool {
    let store = crate::config::get_home_dir().join(".codeg").join("skills");
    let store = fs::canonicalize(&store).unwrap_or(store);
    if let Ok(real) = fs::canonicalize(path) {
        if real.starts_with(&store) {
            return true;
        }
    }
    match fs::read_link(path) {
        Ok(link) => {
            let resolved = if link.is_absolute() {
                link
            } else {
                path.parent()
                    .map(|parent| parent.join(&link))
                    .unwrap_or(link)
            };
            fs::canonicalize(&resolved)
                .map(|real| real.starts_with(&store))
                .unwrap_or_else(|_| resolved.starts_with(&store))
        }
        Err(_) => false,
    }
}

fn skill_description(dir: &Path) -> String {
    SkillService::skill_frontmatter_description(dir)
}

fn scan_roots(token: AgentToken) -> Result<Vec<PathBuf>, AppError> {
    Ok(vec![token.projection_root()?])
}

fn resolve_open_source(
    cand: &SkillCandidate,
    field: &BTreeMap<String, Vec<(PathBuf, String)>>,
    catalog: &LoadedCatalog,
) -> Result<PathBuf, AppError> {
    if cand.provenance == "catalog-managed" {
        let skill = catalog
            .get(&cand.name)
            .ok_or_else(|| AppError::InvalidInput(format!("货架没有 {}", cand.name)))?;
        return catalog.materialize_source(skill);
    }
    field
        .get(&cand.name)
        .and_then(|v| v.first())
        .map(|(p, _)| p.clone())
        .ok_or_else(|| AppError::InvalidInput(format!("现场没有 {}", cand.name)))
}

fn ingest_skill(src: &Path, name: &str) -> Result<(), AppError> {
    let name = sanitize_skill_name(name)?;
    let dest = library_skill_dir(&name)?;
    if let (Ok(src_real), Ok(dest_real)) = (fs::canonicalize(src), fs::canonicalize(&dest)) {
        if src_real == dest_real {
            return Ok(());
        }
    }
    let parent = library_root()?;
    fs::create_dir_all(&parent).map_err(|e| AppError::io(&parent, e))?;
    let temp = tempfile::tempdir_in(&parent).map_err(|e| AppError::io(&parent, e))?;
    let staging = temp.path().join("skill");
    copy_dir(src, &staging)?;
    if dest.exists() {
        fs::remove_dir_all(&dest).map_err(|e| AppError::io(&dest, e))?;
    }
    fs::rename(&staging, &dest).map_err(|e| AppError::io(&dest, e))
}

fn reject_local_draft_overwrite(
    state: &ControlState,
    name: &str,
    incoming: &Path,
) -> Result<(), AppError> {
    let Some(existing) = state.library.iter().find(|s| s.name == name) else {
        return Ok(());
    };
    if existing.provenance != "local-draft" {
        return Ok(());
    }
    let dest = library_skill_dir(name)?;
    if !dest.exists() {
        return Ok(());
    }
    let current = content_hash(&dest)?;
    let incoming_hash = content_hash(incoming)?;
    if current != incoming_hash {
        return Err(AppError::InvalidInput(format!(
            "货架不得静默覆盖 local-draft: {name}"
        )));
    }
    Ok(())
}

fn library_root() -> Result<PathBuf, AppError> {
    Ok(SkillService::resolve_ssot_dir())
}

fn library_skill_dir(name: &str) -> Result<PathBuf, AppError> {
    Ok(library_root()?.join(sanitize_skill_name(name)?))
}

/// The caller holds the same Skills lock as open/install/sync. Only move the
/// current library, never old matrix rows or foreign directories. Rename (not
/// copy/delete) keeps the original tree intact on failure, including hidden files.
pub(crate) fn migrate_library(
    state: &ControlState,
    old: &Path,
    new: &Path,
    persist: impl FnOnce() -> Result<(), AppError>,
) -> anyhow::Result<()> {
    let agents = parse_agents(&state.in_use_agents)?;
    let roots = agents
        .iter()
        .map(|agent| agent.projection_root())
        .collect::<Result<Vec<_>, _>>()?;
    anyhow::ensure!(
        !SkillService::paths_overlap(old, new),
        "Skill storage roots overlap"
    );
    for root in &roots {
        anyhow::ensure!(
            !root.is_symlink()
                && !SkillService::paths_overlap(root, old)
                && !SkillService::paths_overlap(root, new),
            "Invalid Skills projection root: {}",
            root.display()
        );
    }
    struct ProjectionMove {
        link: PathBuf,
        name: String,
        copy: bool,
        previous: Option<PathBuf>,
        target: PathBuf,
    }
    let mut moves = Vec::new();
    let mut projections = Vec::new();
    for entry in &state.library {
        let name = sanitize_skill_name(&entry.name)?;
        let source = old.join(&name);
        let target = new.join(&name);
        anyhow::ensure!(
            source.symlink_metadata()?.is_dir() && source.join("SKILL.md").is_file(),
            "Missing Core skill: {name}"
        );
        anyhow::ensure!(
            matches!(target.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "Skill destination occupied: {}",
            target.display()
        );
        let canonical = source.canonicalize()?;
        let source_hash = content_hash(&source)?;
        for (agent, root) in agents.iter().zip(&roots) {
            let link = root.join(&name);
            if agent.requires_copy_projection() {
                anyhow::ensure!(
                    is_real_directory(&link) && content_hash(&link)? == source_hash,
                    "Projection is missing or foreign: {}",
                    link.display()
                );
                projections.push(ProjectionMove {
                    link,
                    name: name.clone(),
                    copy: true,
                    previous: None,
                    target: target.clone(),
                });
            } else {
                anyhow::ensure!(
                    link.is_symlink() && link.canonicalize()? == canonical,
                    "Projection is missing or foreign: {}",
                    link.display()
                );
                projections.push(ProjectionMove {
                    link: link.clone(),
                    name: name.clone(),
                    copy: false,
                    previous: Some(fs::read_link(link)?),
                    target: target.clone(),
                });
            }
        }
        moves.push((source, target));
    }

    let mut moved = 0;
    let mut detached = 0;
    let result = (|| -> anyhow::Result<()> {
        for (source, target) in &moves {
            fs::rename(source, target)?;
            moved += 1;
        }
        for projection in &projections {
            if projection.copy {
                anyhow::ensure!(
                    is_real_directory(&projection.link)
                        && content_hash(&projection.link)? == content_hash(&projection.target)?,
                    "Projection changed during migration: {}",
                    projection.link.display()
                );
                fs::remove_dir_all(&projection.link)?;
                detached += 1;
                copy_dir(&projection.target, &projection.link)?;
            } else {
                remove_dir_symlink(&projection.link)?;
                detached += 1;
                symlink_dir(&projection.target, &projection.link)?;
            }
        }
        persist()?;
        Ok(())
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        for (source, target) in moves[..moved].iter().rev() {
            if let Err(err) = fs::rename(target, source) {
                failures.push(format!("{}: {err}", source.display()));
            }
        }
        for projection in projections[..detached].iter().rev() {
            let restored = if projection.copy {
                let source = old.join(&projection.name);
                let restore = || -> Result<(), AppError> {
                    if projection.link.symlink_metadata().is_ok() {
                        if !is_real_directory(&projection.link) {
                            return Err(AppError::Conflict(format!(
                                "回滚时投影已被外来文件替换: {}",
                                projection.link.display()
                            )));
                        }
                        fs::remove_dir_all(&projection.link)
                            .map_err(|e| AppError::io(&projection.link, e))?;
                    }
                    copy_dir(&source, &projection.link)
                };
                restore()
            } else {
                let previous = projection
                    .previous
                    .as_deref()
                    .expect("symlink projection keeps previous target");
                let restore = || -> Result<(), AppError> {
                    if fs::read_link(&projection.link).as_ref().ok() == Some(&projection.target) {
                        remove_dir_symlink(&projection.link)?;
                    }
                    symlink_dir(previous, &projection.link)
                };
                restore()
            };
            if let Err(err) = restored {
                failures.push(format!("{}: {err}", projection.link.display()));
            }
        }
        if !failures.is_empty() {
            anyhow::bail!("{error}; Skills rollback failed: {}", failures.join(", "));
        }
        return Err(error);
    }
    Ok(())
}

type PriorHashes = BTreeMap<String, String>;

fn ledger_hashes(state: &ControlState) -> PriorHashes {
    state
        .library
        .iter()
        .map(|entry| (entry.name.clone(), entry.content_hash.clone()))
        .collect()
}

fn project_all(state: &ControlState) -> Result<(), AppError> {
    project_all_with_prior(state, &BTreeMap::new())
}

fn project_all_with_prior(state: &ControlState, prior: &PriorHashes) -> Result<(), AppError> {
    let mut ignored = Vec::new();
    project_all_with_claimed(state, &HashSet::new(), prior, &mut ignored)
}

fn project_all_with_claimed(
    state: &ControlState,
    claimed_field_links: &HashSet<PathBuf>,
    prior: &PriorHashes,
    replaced_links: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), AppError> {
    for token_s in &state.in_use_agents {
        let token = AgentToken::parse(token_s)?;
        let root = token.projection_root()?;
        ensure_real_projection_root(token, &root)?;
        for skill in &state.library {
            let dest = root.join(&skill.name);
            let src = library_skill_dir(&skill.name)?;
            if token.requires_copy_projection() {
                let prior_hash = prior
                    .get(&skill.name)
                    .map(String::as_str)
                    .or(Some(skill.content_hash.as_str()));
                replace_with_copy_inner(
                    &dest,
                    &src,
                    prior_hash,
                    claimed_field_links,
                    replaced_links,
                )?;
            } else {
                replace_with_symlink_inner(&dest, &src, claimed_field_links, replaced_links)?;
            }
        }
    }
    Ok(())
}

/// Whether a projection currently holds the exact Core library copy for this
/// agent: symlink agents compare the link target, copy agents compare content.
pub(crate) fn projection_matches(
    token: AgentToken,
    dest: &Path,
    library_dir: &Path,
) -> Result<bool, AppError> {
    if token.requires_copy_projection() {
        if !is_real_directory(dest) || !is_real_directory(library_dir) {
            return Ok(false);
        }
        Ok(content_hash(dest)? == content_hash(library_dir)?)
    } else {
        Ok(fs::read_link(dest).ok().as_deref() == Some(library_dir))
    }
}

fn replace_with_copy_inner(
    dest: &Path,
    src: &Path,
    prior_hash: Option<&str>,
    claimed_field_links: &HashSet<PathBuf>,
    replaced_links: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), AppError> {
    if !src.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "投影源目录缺失，拒绝处理目标: {}",
            src.display()
        )));
    }
    if dest.exists() || dest.symlink_metadata().is_ok() {
        let meta = fs::symlink_metadata(dest).map_err(|e| AppError::io(dest, e))?;
        if meta.file_type().is_symlink() {
            // An old managed link is upgraded to a real copy: agy 1.5.29+ refuses
            // links that resolve outside the shared config directory. During
            // first open, a field symlink explicitly chosen as an ingestion
            // candidate may be adopted once its content matches the ingested copy.
            let owned = fs::read_link(dest).is_ok_and(|target| target == src);
            let claimed = claimed_field_links.contains(dest)
                && dest.is_dir()
                && content_hash(dest)? == content_hash(src)?;
            if owned || claimed {
                let original = fs::read_link(dest).map_err(|e| AppError::io(dest, e))?;
                replace_projection_with_copy(src, dest)?;
                replaced_links.push((dest.to_path_buf(), original));
                return Ok(());
            }
            return Err(AppError::InvalidInput(format!(
                "投影 symlink 不是当前库拥有的目标，拒绝替换: {}",
                dest.display()
            )));
        } else if meta.is_dir() {
            let dest_hash = content_hash(dest)?;
            if dest_hash == content_hash(src)? {
                return Ok(());
            }
            if prior_hash == Some(dest_hash.as_str()) {
                replace_projection_with_copy(src, dest)?;
                return Ok(());
            }
            return Err(AppError::InvalidInput(format!(
                "投影目标是外来目录，拒绝覆盖: {}",
                dest.display()
            )));
        } else {
            return Err(AppError::InvalidInput(format!(
                "投影目标被占用: {}",
                dest.display()
            )));
        }
    } else if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    replace_projection_with_copy(src, dest)
}

fn replace_projection_with_copy(src: &Path, dest: &Path) -> Result<(), AppError> {
    let parent = dest
        .parent()
        .ok_or_else(|| AppError::InvalidInput(format!("投影目标没有父目录: {}", dest.display())))?;
    fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    let temp = tempfile::tempdir_in(parent).map_err(|e| AppError::io(parent, e))?;
    let staging = temp.path().join("skill");
    copy_dir(src, &staging)?;
    if let Ok(meta) = fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            remove_dir_symlink(dest)?;
        } else if meta.is_dir() {
            fs::remove_dir_all(dest).map_err(|e| AppError::io(dest, e))?;
        } else {
            return Err(AppError::InvalidInput(format!(
                "投影目标被占用: {}",
                dest.display()
            )));
        }
    }
    fs::rename(&staging, dest).map_err(|e| AppError::io(dest, e))
}

fn ensure_real_projection_root(token: AgentToken, root: &Path) -> Result<(), AppError> {
    if let Ok(meta) = fs::symlink_metadata(root) {
        if meta.file_type().is_symlink() {
            if token != AgentToken::Claude || !is_historical_claude_cursor_link(root) {
                return Err(AppError::InvalidInput(format!(
                    "投影根是不受认可的目录 symlink，拒绝修改: {}",
                    root.display()
                )));
            }
            remove_dir_symlink(root)?;
        }
    }
    fs::create_dir_all(root).map_err(|e| AppError::io(root, e))
}

/// The only whole-root link the Core contract grandfathered is Claude pointing
/// at a real Cursor skills directory. Canonicalizing both endpoints also
/// recognizes relative historical links without accepting broken or foreign
/// targets. Merely being a directory symlink is never sufficient proof.
fn is_historical_claude_cursor_link(root: &Path) -> bool {
    let Ok(cursor_root) = AgentToken::Cursor.projection_root() else {
        return false;
    };
    let Ok(cursor_meta) = fs::symlink_metadata(&cursor_root) else {
        return false;
    };
    if !cursor_meta.is_dir() || cursor_meta.file_type().is_symlink() {
        return false;
    }
    matches!(
        (fs::canonicalize(root), fs::canonicalize(&cursor_root)),
        (Ok(claude), Ok(cursor)) if claude == cursor
    )
}

fn prune_retired_catalog_skills(
    state: &mut ControlState,
    catalog: &LoadedCatalog,
) -> Result<(), AppError> {
    if catalog.skills.is_empty() {
        return Ok(());
    }
    let retired: Vec<String> = state
        .library
        .iter()
        .filter(|s| s.provenance == "catalog-managed" && catalog.get(&s.name).is_none())
        .map(|s| s.name.clone())
        .collect();
    if retired.is_empty() {
        return Ok(());
    }
    let agents = parse_agents(&state.in_use_agents)?;
    for name in &retired {
        let dir = library_skill_dir(name)?;
        let dir_hash = content_hash(&dir).ok();
        for agent in &agents {
            let link = agent.projection_root()?.join(name);
            if agent.requires_copy_projection() {
                if is_real_directory(&link)
                    && dir_hash.is_some()
                    && content_hash(&link).ok() == dir_hash
                {
                    fs::remove_dir_all(&link).map_err(|e| AppError::io(&link, e))?;
                }
            } else if fs::read_link(&link).ok().as_deref() == Some(dir.as_path()) {
                remove_dir_symlink(&link)?;
            }
        }
        if let Ok(meta) = dir.symlink_metadata() {
            if !meta.file_type().is_symlink() {
                fs::remove_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
            }
        }
    }
    let retired_set: HashSet<String> = retired.into_iter().collect();
    state.library.retain(|s| !retired_set.contains(&s.name));
    Ok(())
}

fn apply_catalog_updates(
    state: &mut ControlState,
    catalog: &LoadedCatalog,
    only: Option<&str>,
) -> Result<(), AppError> {
    let names: Vec<String> = state
        .library
        .iter()
        .filter(|s| s.provenance == "catalog-managed")
        .filter(|s| only.map(|n| n == s.name).unwrap_or(true))
        .filter(|s| is_behind(s, catalog))
        .map(|s| s.name.clone())
        .collect();
    if names.is_empty() && only.is_some() {
        if let Some(name) = only {
            if !state.library.iter().any(|s| s.name == name) {
                return Err(AppError::InvalidInput(format!("库里没有 {name}")));
            }
        }
    }
    for name in &names {
        let Some(entry) = state.library.iter().find(|s| s.name == *name) else {
            continue;
        };
        let dir = library_skill_dir(name)?;
        if dir.exists() {
            let disk = content_hash(&dir)?;
            if disk != entry.content_hash {
                return Err(AppError::InvalidInput(format!(
                    "catalog-managed 副本被改脏，拒绝覆盖: {name}"
                )));
            }
        }
        let skill = catalog
            .get(name)
            .ok_or_else(|| AppError::InvalidInput(format!("货架没有 {name}")))?;
        let src = catalog.materialize_source(skill)?;
        ingest_skill(&src, name)?;
        let hash = content_hash(&library_skill_dir(name)?)?;
        let proof = tree_proof(&library_skill_dir(name)?)?;
        let source = catalog_source(skill, catalog)?;
        if let Some(slot) = state.library.iter_mut().find(|s| s.name == *name) {
            slot.content_hash = hash;
            slot.catalog_revision = Some(catalog.revision.clone());
            slot.source = Some(source);
            slot.proof = Some(proof);
        }
    }
    Ok(())
}

fn is_behind(entry: &LibraryEntry, catalog: &LoadedCatalog) -> bool {
    if entry.provenance != "catalog-managed" {
        return false;
    }
    let Some(skill) = catalog.get(&entry.name) else {
        return false;
    };
    if entry.catalog_revision.as_deref() != Some(catalog.revision.as_str()) {
        return true;
    }
    match catalog.source_dir(skill) {
        Ok(src) => content_hash(&src)
            .map(|h| h != entry.content_hash)
            .unwrap_or(true),
        Err(_) => true,
    }
}

fn inspect_runtime(
    state: &ControlState,
    projections: &mut Vec<Projection>,
    foreign: &mut Vec<String>,
    broken: &mut Vec<String>,
    duplicate: &mut Vec<String>,
) -> Result<(), AppError> {
    let lib_names: HashSet<_> = state.library.iter().map(|s| s.name.as_str()).collect();
    let library = library_root()?;
    for token_s in &state.in_use_agents {
        let token = AgentToken::parse(token_s)?;
        let roots = vec![token.projection_root()?];
        let mut aligned = 0usize;
        let mut desc_chars = 0usize;
        let mut seen = HashSet::new();
        for root in roots {
            if !root.exists() {
                continue;
            }
            for entry in fs::read_dir(&root).map_err(|e| AppError::io(&root, e))? {
                let entry = entry.map_err(|e| AppError::io(&root, e))?;
                let path = entry.path();
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                if !seen.insert(name.clone()) {
                    duplicate.push(format!("{token_s}/{name}"));
                }
                let meta = match fs::symlink_metadata(&path) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if meta.file_type().is_symlink() && fs::canonicalize(&path).is_err() {
                    broken.push(path.display().to_string());
                    continue;
                }
                if lib_names.contains(name.as_str()) {
                    if token.requires_copy_projection()
                        && !projection_matches(token, &path, &library.join(&name))?
                    {
                        broken.push(path.display().to_string());
                        continue;
                    }
                    aligned += 1;
                    if let Ok(md) = fs::read_to_string(path.join("SKILL.md")) {
                        desc_chars += md.chars().count();
                    }
                } else if path.join("SKILL.md").is_file() {
                    foreign.push(format!("{token_s}/{name}"));
                }
            }
        }
        projections.push(Projection {
            agent: token_s.clone(),
            aligned: aligned == state.library.len(),
            skill_count: aligned,
            description_chars: desc_chars,
        });
    }
    Ok(())
}

struct LibrarySnapshot {
    state: ControlState,
    created: Vec<String>,
    fields: Vec<(PathBuf, tempfile::TempDir)>,
    dirs: BTreeMap<String, Option<tempfile::TempDir>>,
}

fn snapshot_library(state: &ControlState) -> Result<LibrarySnapshot, AppError> {
    let mut dirs = BTreeMap::new();
    for skill in &state.library {
        let src = library_skill_dir(&skill.name)?;
        if src.exists() {
            let backup = tempfile::tempdir().map_err(|e| AppError::io(std::env::temp_dir(), e))?;
            copy_dir(&src, backup.path())?;
            dirs.insert(skill.name.clone(), Some(backup));
        } else {
            dirs.insert(skill.name.clone(), None);
        }
    }
    Ok(LibrarySnapshot {
        created: Vec::new(),
        fields: Vec::new(),
        state: state.clone(),
        dirs,
    })
}

fn restore_snapshot(db: &Database, snapshot: LibrarySnapshot) -> Result<(), AppError> {
    let restored_fields: HashSet<PathBuf> = snapshot
        .fields
        .iter()
        .map(|(field, _)| field.clone())
        .collect();
    for (field, backup) in snapshot.fields {
        let original = backup.keep().join("original");
        match field.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => remove_dir_symlink(&field)?,
            Ok(meta) if meta.is_dir() => {
                fs::remove_dir_all(&field).map_err(|e| AppError::io(&field, e))?;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(AppError::io(&field, error)),
        }
        fs::rename(&original, &field).map_err(|e| AppError::io(&original, e))?;
        if let Some(parent) = original.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
    let agents = parse_agents(&snapshot.state.in_use_agents)?;
    // Copy projections are not links, so drop the Core-owned copies whose
    // content is about to change or disappear before the library is restored.
    let mut touched: HashSet<String> = snapshot.created.iter().cloned().collect();
    touched.extend(snapshot.dirs.keys().cloned());
    for agent in &agents {
        if !agent.requires_copy_projection() {
            continue;
        }
        let root = agent.projection_root()?;
        for name in &touched {
            let dest = root.join(name);
            // A restored field directory is the user's original input, never a
            // Core-owned projection, even when its content matches the library.
            if restored_fields.contains(&dest) || !is_real_directory(&dest) {
                continue;
            }
            let Ok(dest_hash) = content_hash(&dest) else {
                continue;
            };
            let lib = library_skill_dir(name)?;
            let lib_hash = if is_real_directory(&lib) {
                content_hash(&lib).ok()
            } else {
                None
            };
            let backup_hash = snapshot
                .dirs
                .get(name)
                .and_then(|backup| backup.as_ref())
                .and_then(|backup| content_hash(backup.path()).ok());
            if lib_hash.as_deref() == Some(dest_hash.as_str())
                || backup_hash.as_deref() == Some(dest_hash.as_str())
            {
                fs::remove_dir_all(&dest).map_err(|e| AppError::io(&dest, e))?;
            }
        }
    }
    // Roll back only the paths this batch created, not every directory absent
    // from the SQLite library (the shared root may also contain foreign skills).
    for name in snapshot.created {
        let dest = library_skill_dir(&name)?;
        for agent in &agents {
            if agent.requires_copy_projection() {
                continue;
            }
            let link = agent.projection_root()?.join(&name);
            if fs::read_link(&link).is_ok_and(|target| target == dest) {
                remove_dir_symlink(&link)?;
            }
        }
        fs::remove_dir_all(&dest).map_err(|e| AppError::io(&dest, e))?;
    }
    for (name, backup) in snapshot.dirs {
        let dest = library_skill_dir(&name)?;
        if dest.exists() {
            let _ = fs::remove_dir_all(&dest);
        }
        if let Some(backup) = backup {
            copy_dir(backup.path(), &dest)?;
        }
    }
    save_state(db, &snapshot.state)?;
    write_marker(&snapshot.state)?;
    let _ = project_all(&snapshot.state);
    Ok(())
}

fn rollback_open(
    db: &Database,
    selected: &[SkillCandidate],
    replaced_links: &[(PathBuf, PathBuf)],
) -> Result<(), AppError> {
    for (dest, original_target) in replaced_links {
        match dest.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                let _ = remove_dir_symlink(dest);
            }
            Ok(meta) if meta.is_dir() => {
                let _ = fs::remove_dir_all(dest);
            }
            _ => {}
        }
        let _ = symlink_dir(original_target, dest);
    }
    for cand in selected {
        if let Ok(dir) = library_skill_dir(&cand.name) {
            if dir.exists() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
    let closed = ControlState::closed();
    save_state(db, &closed)?;
    clear_marker()?;
    Ok(())
}

fn upsert_library(state: &mut ControlState, entry: LibraryEntry) {
    if let Some(slot) = state.library.iter_mut().find(|s| s.name == entry.name) {
        *slot = entry;
    } else {
        state.library.push(entry);
    }
}

fn installation_source(
    name: &str,
    catalog: &LoadedCatalog,
) -> Result<Option<crate::platform::profile::SkillSource>, AppError> {
    let Some(skill) = catalog.get(name) else {
        return Ok(None);
    };
    catalog_source(skill, catalog).map(Some)
}

fn catalog_source(
    skill: &CatalogSkill,
    catalog: &LoadedCatalog,
) -> Result<crate::platform::profile::SkillSource, AppError> {
    use crate::platform::profile::{SkillSource, SourceKind};
    match skill.source.kind.as_str() {
        "self" => Ok(SkillSource {
            kind: SourceKind::Self_,
            repo: catalog.repo.clone(),
            revision: catalog.revision.clone(),
            path: skill
                .source
                .path
                .clone()
                .unwrap_or_else(|| skill.name.clone()),
        }),
        "git" => Ok(SkillSource {
            kind: SourceKind::Git,
            repo: skill.source.repo.clone().ok_or_else(|| {
                AppError::InvalidInput(format!("Git source 缺 repo: {}", skill.name))
            })?,
            revision: skill.source.revision.clone().ok_or_else(|| {
                AppError::InvalidInput(format!("Git source 缺 revision: {}", skill.name))
            })?,
            path: skill.source.path.clone().ok_or_else(|| {
                AppError::InvalidInput(format!("Git source 缺 path: {}", skill.name))
            })?,
        }),
        other => Err(AppError::InvalidInput(format!("未知 source kind: {other}"))),
    }
}

fn tree_proof(dir: &Path) -> Result<String, AppError> {
    crate::platform::prove_path(dir)
        .map(|proof| proof.digest)
        .map_err(|error| AppError::InvalidInput(format!("技能树证明失败: {error}")))
}

fn content_hash(dir: &Path) -> Result<String, AppError> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in files {
        let abs = dir.join(&rel);
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0]);
        let bytes = fs::read(&abs).map_err(|e| AppError::io(&abs, e))?;
        hasher.update(&bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files(root: &Path, current: &Path, out: &mut Vec<PathBuf>) -> Result<(), AppError> {
    if !current.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(current).map_err(|e| AppError::io(current, e))? {
        let entry = entry.map_err(|e| AppError::io(current, e))?;
        if entry.file_name() == "__pycache__" || entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        reject_dir_symlink(&path)?;
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else {
            out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    Ok(())
}

fn reject_dir_symlink(path: &Path) -> Result<(), AppError> {
    let meta = fs::symlink_metadata(path).map_err(|e| AppError::io(path, e))?;
    if meta.file_type().is_symlink() {
        let target_is_dir = fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        if target_is_dir {
            return Err(AppError::InvalidInput(format!(
                "技能包内含目录 symlink，拒绝: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn copy_dir(src: &Path, dest: &Path) -> Result<(), AppError> {
    fs::create_dir_all(dest).map_err(|e| AppError::io(dest, e))?;
    for entry in fs::read_dir(src).map_err(|e| AppError::io(src, e))? {
        let entry = entry.map_err(|e| AppError::io(src, e))?;
        if entry.file_name() == "__pycache__" || entry.file_name() == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dest.join(entry.file_name());
        reject_dir_symlink(&from)?;
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| AppError::io(&from, e))?;
        }
    }
    Ok(())
}

fn replace_with_symlink_inner(
    dest: &Path,
    src: &Path,
    claimed_field_links: &HashSet<PathBuf>,
    replaced_links: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), AppError> {
    if !src.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "投影源目录缺失，拒绝处理目标: {}",
            src.display()
        )));
    }
    if dest.exists() || dest.symlink_metadata().is_ok() {
        let meta = fs::symlink_metadata(dest).map_err(|e| AppError::io(dest, e))?;
        if meta.file_type().is_symlink() {
            // A link is owned only when its stored target is the exact library
            // path this projection is meant to contain. Wrong and broken links
            // are foreign: never unlink them and then hope the target was safe.
            // During first open, a field symlink explicitly chosen as an
            // ingestion candidate may be adopted once its target still matches
            // the ingested library copy.
            if fs::read_link(dest).is_ok_and(|target| target == src) {
                return Ok(());
            }
            if claimed_field_links.contains(dest) && dest.is_dir() {
                let dest_hash = content_hash(dest)?;
                let src_hash = content_hash(src)?;
                if dest_hash == src_hash {
                    let original_target = fs::read_link(dest).map_err(|e| AppError::io(dest, e))?;
                    remove_dir_symlink(dest)?;
                    symlink_dir(src, dest)?;
                    replaced_links.push((dest.to_path_buf(), original_target));
                    return Ok(());
                }
            }
            return Err(AppError::InvalidInput(format!(
                "投影 symlink 不是当前库拥有的目标，拒绝替换: {}",
                dest.display()
            )));
        } else if meta.is_dir() {
            // First-open may adopt a historical real directory only when its
            // complete content already matches the ingested library copy.
            let dest_hash = content_hash(dest)?;
            let src_hash = content_hash(src)?;
            if dest_hash == src_hash {
                fs::remove_dir_all(dest).map_err(|e| AppError::io(dest, e))?;
            } else {
                return Err(AppError::InvalidInput(format!(
                    "投影目标是外来目录，拒绝覆盖: {}",
                    dest.display()
                )));
            }
        } else {
            return Err(AppError::InvalidInput(format!(
                "投影目标被占用: {}",
                dest.display()
            )));
        }
    } else if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    symlink_dir(src, dest)
}

fn symlink_dir(src: &Path, dest: &Path) -> Result<(), AppError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dest).map_err(|e| AppError::io(dest, e))
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(src, dest).map_err(|e| AppError::io(dest, e))
    }
}
