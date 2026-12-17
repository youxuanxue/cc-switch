use std::fs;
use std::path::{Path, PathBuf};

use cc_switch_lib::{skills_core, AppState, AppType, SkillService, DEFAULT_CATALOG_REPO};

use crate::support::{create_test_state, ensure_test_home, reset_test_fs, test_mutex};

fn write_skill(dir: &Path, name: &str, body: &str) {
    fs::create_dir_all(dir).expect("create skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {body}\n---\n{body}\n"),
    )
    .expect("write SKILL.md");
}

fn write_catalog(home: &Path, revision: &str, skills: &[(&str, bool, &str)]) -> PathBuf {
    let catalog_dir = home.join("catalog");
    fs::create_dir_all(&catalog_dir).expect("catalog dir");
    let mut yaml = format!("repo: {DEFAULT_CATALOG_REPO}\nrevision: \"{revision}\"\nskills:\n");
    for (name, recommended, body) in skills {
        let skill_dir = catalog_dir.join(name);
        write_skill(&skill_dir, name, body);
        yaml.push_str(&format!(
            "  - name: {name}\n    recommended: {recommended}\n    source:\n      kind: self\n      path: {name}\n"
        ));
    }
    let path = catalog_dir.join("skills.yaml");
    fs::write(&path, yaml).expect("write catalog");
    std::env::set_var("CC_SWITCH_CATALOG", &path);
    path
}

fn marker_path(home: &Path) -> PathBuf {
    home.join(".cc-switch").join("skills-control.json")
}

fn library_dir() -> PathBuf {
    SkillService::get_ssot_dir().expect("ssot")
}

fn read_link(path: &Path) -> PathBuf {
    fs::read_link(path).unwrap_or_else(|e| panic!("read_link {}: {e}", path.display()))
}

fn setup() -> (std::sync::MutexGuard<'static, ()>, PathBuf, AppState) {
    let guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let home = ensure_test_home().to_path_buf();
    for extra in [".cursor", ".hermes", ".pi", ".agents"] {
        let path = home.join(extra);
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
    }
    std::env::remove_var("CC_SWITCH_CATALOG");
    let state = create_test_state().expect("state");
    (guard, home, state)
}

#[test]
fn closed_shop_rejects_writes_and_allows_readonly() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "a".repeat(40).as_str(), &[("rec-one", true, "rec")]);

    let err = skills_core::install(db, &["rec-one".into()]).expect_err("install closed");
    assert!(err.to_string().contains("未开张") || err.to_string().contains("closed"));

    assert!(skills_core::import_paths(db, &[home.join("nope")]).is_err());
    assert!(skills_core::sync(db, false).is_err());
    assert!(skills_core::upgrade(db, None).is_err());
    assert!(skills_core::follow_catalog(db, false).is_err());
    assert!(skills_core::agents_add(db, "codex").is_err());
    assert!(skills_core::uninstall(db, &["rec-one".into()]).is_err());

    let report = skills_core::doctor(db).expect("doctor");
    assert!(!report.open);
    assert!(report.library.is_empty());
    assert!(report.in_use_agents.is_empty());
    assert_eq!(report.schema, 1);
    assert!(report.follow_catalog);
    assert_eq!(report.catalog_ref.repo, DEFAULT_CATALOG_REPO);

    skills_core::sync(db, true).expect("sync --check is readonly");
    assert!(!marker_path(&home).exists());
}

#[test]
fn open_zero_agents_is_rejected_and_does_not_write() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let err = skills_core::open(db, &[], &[]).expect_err("zero agents");
    assert!(err.to_string().contains("agent") || err.to_string().contains("在用"));
    assert!(!marker_path(&home).exists());
    assert!(!skills_core::doctor(db).unwrap().open);
}

#[test]
fn open_writes_marker_and_rejects_second_open() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "b".repeat(40).as_str(), &[("rec-one", true, "rec")]);

    skills_core::open(db, &["codex".into()], &[]).expect("open empty bench");
    assert!(marker_path(&home).exists());
    let marker: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(marker_path(&home)).unwrap()).unwrap();
    assert_eq!(marker["owner"], "cc-switch");
    assert_eq!(marker["schema"], 1);
    assert_eq!(marker["in_use_agents"][0], "codex");
    assert_eq!(marker["follow_catalog"], true);

    let report = skills_core::doctor(db).unwrap();
    assert!(report.open);
    assert_eq!(report.in_use_agents, vec!["codex"]);
    assert!(report.library.is_empty());
    assert!(
        report.legacy_writers_stopped.is_empty(),
        "marker presence is not discover/quiesce/verify evidence"
    );

    assert!(skills_core::open(db, &["codex".into()], &[]).is_err());
}

#[test]
fn ordinary_doctor_does_not_claim_legacy_writers_stopped_or_promote_runtime_payloads() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let runtime = home.join(".codex").join("skills");
    for name in ["secrets-bundle", "gemini0-launcher"] {
        write_skill(&runtime.join(name), name, "operational-only");
    }

    skills_core::open(db, &["codex".into()], &[]).unwrap();
    assert!(marker_path(&home).is_file());
    let ordinary = skills_core::doctor(db).unwrap();
    assert!(ordinary.legacy_writers_stopped.is_empty());
    assert!(ordinary.library.is_empty());
    for name in ["secrets-bundle", "gemini0-launcher"] {
        assert!(runtime.join(name).join("SKILL.md").is_file());
        assert!(!SkillService::resolve_ssot_dir().join(name).exists());
    }
}

#[test]
fn doctor_does_not_create_ssot_or_missing_projection_roots() {
    let (_guard, _home, state) = setup();
    let db = &*state.db;
    skills_core::open(db, &["codex".into()], &[]).unwrap();
    let projection = SkillService::get_app_skills_dir(&AppType::Codex).unwrap();
    fs::remove_dir_all(&projection).unwrap();
    let ssot = SkillService::resolve_ssot_dir();
    assert!(!ssot.exists());

    let report = skills_core::doctor(db).unwrap();
    assert!(report.open);
    assert!(!projection.exists());
    assert!(!ssot.exists());
}

#[test]
fn empty_machine_recommended_is_catalog_managed() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(
        &home,
        "c".repeat(40).as_str(),
        &[("rec-one", true, "rec"), ("extra", false, "no")],
    );

    let preview = skills_core::preview_first_open(db, &["codex".into()]).unwrap();
    assert_eq!(
        preview
            .candidates
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-one"]
    );
    assert_eq!(preview.candidates[0].provenance, "catalog-managed");
    assert_eq!(preview.candidates[0].description, "rec");

    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let report = skills_core::doctor(db).unwrap();
    assert_eq!(report.library.len(), 1);
    assert_eq!(report.library[0].name, "rec-one");
    assert_eq!(report.library[0].provenance, "catalog-managed");
    assert!(!report.library.iter().any(|s| s.provenance == "bundled"));

    let dest = SkillService::get_app_skills_dir(&AppType::Codex)
        .unwrap()
        .join("rec-one");
    assert!(dest.exists());
}

#[test]
fn field_skill_is_local_draft_and_not_promoted() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(
        &home,
        "d".repeat(40).as_str(),
        &[("field-one", true, "same-hash-body")],
    );
    write_skill(
        &home.join(".codex").join("skills").join("field-one"),
        "field-one",
        "same-hash-body",
    );

    let preview = skills_core::preview_first_open(db, &["codex".into()]).unwrap();
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].provenance, "local-draft");
    assert_eq!(preview.candidates[0].description, "same-hash-body");
    assert!(!preview
        .candidates
        .iter()
        .any(|c| c.provenance == "catalog-managed"));

    skills_core::open(db, &["codex".into()], &["field-one".into()]).unwrap();
    let report = skills_core::doctor(db).unwrap();
    assert_eq!(report.library[0].provenance, "local-draft");
}

#[test]
fn leftover_library_is_not_a_candidate_and_does_not_block_recommended() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "e".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    write_skill(&library_dir().join("old-lib"), "old-lib", "leftover");

    let preview = skills_core::preview_first_open(db, &["codex".into()]).unwrap();
    assert!(!preview.candidates.iter().any(|c| c.name == "old-lib"));
    assert!(preview.candidates.iter().any(|c| c.name == "rec-one"));
}

#[test]
fn codeg_store_symlink_is_not_a_first_open_candidate() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "f".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    let codeg = home.join(".codeg").join("skills").join("tdd");
    write_skill(&codeg, "tdd", "codeg-owned");
    symlink_dir(
        &codeg,
        &home.join(".pi").join("agent").join("skills").join("tdd"),
    );

    let preview = skills_core::preview_first_open(db, &["pi".into()]).unwrap();
    assert!(
        !preview.candidates.iter().any(|c| c.name == "tdd"),
        "CodeG store projections must not pollute first-open"
    );
    assert_eq!(
        preview
            .candidates
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-one"]
    );
    assert_eq!(preview.candidates[0].provenance, "catalog-managed");
}

#[cfg(unix)]
#[test]
fn relative_codeg_store_symlink_is_not_a_first_open_candidate() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "g".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    let codeg = home.join(".codeg").join("skills").join("tdd");
    write_skill(&codeg, "tdd", "codeg-owned");
    let dest_dir = home.join(".pi").join("agent").join("skills");
    fs::create_dir_all(&dest_dir).expect("pi skills");
    let dest = dest_dir.join("tdd");
    std::os::unix::fs::symlink("../../../.codeg/skills/tdd", &dest).expect("relative symlink");

    let preview = skills_core::preview_first_open(db, &["pi".into()]).unwrap();
    assert!(
        !preview.candidates.iter().any(|c| c.name == "tdd"),
        "relative CodeG store projections must not pollute first-open"
    );
    assert_eq!(
        preview
            .candidates
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["rec-one"]
    );
}

#[test]
fn folded_yaml_description_is_not_the_fold_marker() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "h".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    let dir = home.join(".codex").join("skills").join("folded");
    fs::create_dir_all(&dir).expect("skill dir");
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: folded\ndescription: >-\n  Use when reviewing a folded job.\n---\nbody\n",
    )
    .expect("folded SKILL.md");

    let preview = skills_core::preview_first_open(db, &["codex".into()]).unwrap();
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].name, "folded");
    assert_ne!(preview.candidates[0].description, ">-");
    assert!(
        preview.candidates[0]
            .description
            .contains("reviewing a folded job"),
        "got {:?}",
        preview.candidates[0].description
    );
}

#[test]
fn first_open_same_name_different_hash_fails_closed() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".codex").join("skills").join("shared"),
        "shared",
        "codex-copy",
    );
    write_skill(
        &home.join(".gemini").join("skills").join("shared"),
        "shared",
        "gemini-copy",
    );

    let preview = skills_core::preview_first_open(db, &["codex".into(), "gemini".into()]).unwrap();
    assert!(!preview.conflicts.is_empty());

    let err = skills_core::open(db, &["codex".into(), "gemini".into()], &["shared".into()])
        .expect_err("conflict");
    assert!(err.to_string().contains("冲突") || err.to_string().contains("conflict"));
    assert!(!skills_core::doctor(db).unwrap().open);
    assert!(!marker_path(&home).exists());
    assert!(
        !library_dir().join("shared").exists() || {
            // leftover empty/partial must not be a ledger member
            skills_core::doctor(db).unwrap().library.is_empty()
        }
    );
}

fn symlink_dir(src: &Path, dest: &Path) {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).expect("parent");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(src, dest).expect("symlink dir");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(src, dest).expect("symlink dir");
}

fn remove_dir_link(path: &Path) {
    #[cfg(unix)]
    fs::remove_file(path).expect("remove directory symlink");
    #[cfg(windows)]
    fs::remove_dir(path).expect("remove directory symlink");
}

fn assert_per_skill_link(dest: &Path, lib: &Path) {
    let meta = fs::symlink_metadata(dest).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "{} must be a per-skill symlink",
        dest.display()
    );
    assert_eq!(
        read_link(dest).canonicalize().unwrap(),
        lib.canonicalize().unwrap()
    );
}

fn assert_not_dir_symlink(path: &Path) {
    if !path.exists() {
        return;
    }
    let meta = fs::symlink_metadata(path).unwrap();
    assert!(
        !meta.file_type().is_symlink(),
        "{} must not be a whole-directory symlink",
        path.display()
    );
}

#[test]
fn claude_and_cursor_are_independent_per_skill_projections() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".cursor").join("skills").join("cc-skill"),
        "cc-skill",
        "cursor-side",
    );
    write_skill(
        &home.join(".claude").join("skills").join("cc-skill"),
        "cc-skill",
        "cursor-side",
    );

    let preview = skills_core::preview_first_open(db, &["claude".into(), "cursor".into()]).unwrap();
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].name, "cc-skill");

    skills_core::open(
        db,
        &["claude".into(), "cursor".into()],
        &["cc-skill".into()],
    )
    .unwrap();

    let lib = library_dir().join("cc-skill");
    assert_per_skill_link(&home.join(".cursor").join("skills").join("cc-skill"), &lib);
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    assert_not_dir_symlink(&claude_root);
    assert_per_skill_link(&claude_root.join("cc-skill"), &lib);
    let report = skills_core::doctor(db).unwrap();
    assert_eq!(report.in_use_agents, vec!["claude", "cursor"]);
}

#[test]
fn open_claude_does_not_write_cursor() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".claude").join("skills").join("only-claude"),
        "only-claude",
        "claude-side",
    );
    skills_core::open(db, &["claude".into()], &["only-claude".into()]).unwrap();
    let lib = library_dir().join("only-claude");
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    assert_not_dir_symlink(&claude_root);
    assert_per_skill_link(&claude_root.join("only-claude"), &lib);
    assert!(!home
        .join(".cursor")
        .join("skills")
        .join("only-claude")
        .exists());
}

#[test]
fn open_cursor_does_not_write_claude() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".cursor").join("skills").join("only-cursor"),
        "only-cursor",
        "cursor-side",
    );
    skills_core::open(db, &["cursor".into()], &["only-cursor".into()]).unwrap();
    let lib = library_dir().join("only-cursor");
    assert_per_skill_link(
        &home.join(".cursor").join("skills").join("only-cursor"),
        &lib,
    );
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    assert!(!claude_root.join("only-cursor").exists());
    assert_not_dir_symlink(&claude_root);
}

#[test]
fn historical_claude_dir_symlink_is_uncoupled_when_opening_claude() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let cursor_root = home.join(".cursor").join("skills");
    write_skill(&cursor_root.join("cc-skill"), "cc-skill", "legacy-shared");
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    if claude_root.exists() {
        fs::remove_dir_all(&claude_root).unwrap();
    }
    symlink_dir(&cursor_root, &claude_root);
    assert!(fs::symlink_metadata(&claude_root)
        .unwrap()
        .file_type()
        .is_symlink());

    skills_core::open(db, &["claude".into()], &["cc-skill".into()]).unwrap();

    assert_not_dir_symlink(&claude_root);
    let lib = library_dir().join("cc-skill");
    assert_per_skill_link(&claude_root.join("cc-skill"), &lib);
    assert!(cursor_root.join("cc-skill").join("SKILL.md").is_file());
    let cursor_meta = fs::symlink_metadata(cursor_root.join("cc-skill")).unwrap();
    assert!(
        !cursor_meta.file_type().is_symlink(),
        "opening Claude must not rewrite Cursor"
    );
}

#[test]
fn unrecognized_projection_root_symlinks_are_rejected_and_preserved() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let foreign = home.join("foreign-root");
    write_skill(&foreign.join("sentinel"), "sentinel", "keep-root-target");
    let codex_root = SkillService::get_app_skills_dir(&AppType::Codex).unwrap();
    symlink_dir(&foreign, &codex_root);

    assert!(skills_core::open(db, &["codex".into()], &[]).is_err());
    assert_eq!(read_link(&codex_root), foreign);
    assert!(foreign.join("sentinel").join("SKILL.md").is_file());
    assert!(!marker_path(&home).exists());
}

#[test]
fn claude_root_symlink_to_non_cursor_target_is_rejected_and_preserved() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let foreign = home.join("not-cursor");
    write_skill(&foreign.join("sentinel"), "sentinel", "keep-claude-target");
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    symlink_dir(&foreign, &claude_root);

    assert!(skills_core::open(db, &["claude".into()], &[]).is_err());
    assert_eq!(read_link(&claude_root), foreign);
    assert!(foreign.join("sentinel").join("SKILL.md").is_file());
}

#[test]
fn opening_cursor_does_not_touch_unselected_claude_root_symlink() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let foreign = home.join("unselected-claude-target");
    write_skill(&foreign.join("sentinel"), "sentinel", "keep-unselected");
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    symlink_dir(&foreign, &claude_root);
    write_skill(
        &home.join(".cursor").join("skills").join("cursor-only"),
        "cursor-only",
        "cursor",
    );

    skills_core::open(db, &["cursor".into()], &["cursor-only".into()]).unwrap();
    assert_eq!(read_link(&claude_root), foreign);
    assert!(foreign.join("sentinel").join("SKILL.md").is_file());
}

#[test]
fn rejected_claude_cursor_token() {
    let (_guard, _home, state) = setup();
    let db = &*state.db;
    let err = skills_core::preview_first_open(db, &["claude-cursor".into()]).unwrap_err();
    assert!(err.to_string().contains("废止"));
}

#[test]
fn close_shop_clears_ledger_keeps_links_and_blocks_agents_add() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "f".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();

    let dest = SkillService::get_app_skills_dir(&AppType::Codex)
        .unwrap()
        .join("rec-one");
    assert!(dest.exists());

    skills_core::agents_remove(db, "codex").unwrap();
    let report = skills_core::doctor(db).unwrap();
    assert!(!report.open);
    assert!(report.library.is_empty());
    assert!(
        !marker_path(&home).exists() || {
            let raw = fs::read_to_string(marker_path(&home)).unwrap_or_default();
            raw.trim().is_empty()
                || serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .map(|v| {
                        v.get("in_use_agents")
                            .and_then(|a| a.as_array())
                            .map(|a| a.is_empty())
                            .unwrap_or(true)
                    })
                    .unwrap_or(true)
        }
    );
    assert!(dest.exists(), "关张不拆链接");

    assert!(skills_core::agents_add(db, "codex").is_err());
    assert!(skills_core::install(db, &["rec-one".into()]).is_err());

    let leftover = library_dir().join("rec-one");
    assert!(leftover.exists(), "旧库文件可留盘");
    write_skill(&library_dir().join("ghost"), "ghost", "not-a-candidate");
    let preview = skills_core::preview_first_open(db, &["gemini".into()]).unwrap();
    assert!(
        !preview.candidates.iter().any(|c| c.name == "ghost"),
        "关张后旧库目录不当候选"
    );
    assert!(
        preview
            .candidates
            .iter()
            .any(|c| c.name == "rec-one" && c.provenance == "catalog-managed"),
        "空 Agent 仍只走货架 recommended，不读旧库名单"
    );
}

#[test]
fn reopen_treats_remaining_links_as_field_drafts() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "g".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    skills_core::agents_remove(db, "codex").unwrap();

    let preview = skills_core::preview_first_open(db, &["codex".into()]).unwrap();
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].name, "rec-one");
    assert_eq!(preview.candidates[0].provenance, "local-draft");
}

#[test]
fn install_and_import_are_all_or_nothing() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(
        &home,
        "h".repeat(40).as_str(),
        &[("ok-skill", true, "ok"), ("missing-src", true, "ms")],
    );
    fs::remove_dir_all(home.join("catalog").join("missing-src")).unwrap();
    skills_core::open(db, &["codex".into()], &[]).unwrap();

    assert!(skills_core::install(db, &["ok-skill".into(), "missing-src".into()]).is_err());
    let report = skills_core::doctor(db).unwrap();
    assert!(report.library.is_empty());
    assert!(!library_dir().join("ok-skill").exists());

    let good = home.join("import-good");
    write_skill(&good, "import-good", "ig");
    let bad = home.join("import-bad");
    fs::create_dir_all(&bad).unwrap();
    assert!(skills_core::import_paths(db, &[good.clone(), bad]).is_err());
    assert!(skills_core::doctor(db).unwrap().library.is_empty());
    assert!(!library_dir().join("import-good").exists());
}

#[test]
fn follow_catalog_default_on_and_off_skips_upgrade() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    let rev1 = "1".repeat(40);
    write_catalog(&home, &rev1, &[("rec-one", true, "v1")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    assert!(skills_core::doctor(db).unwrap().follow_catalog);

    write_catalog(&home, &"2".repeat(40), &[("rec-one", true, "v2")]);
    skills_core::follow_catalog(db, false).unwrap();
    skills_core::sync(db, false).unwrap();
    let body = fs::read_to_string(library_dir().join("rec-one").join("SKILL.md")).unwrap();
    assert!(body.contains("v1"), "钉死模式 sync 不换版");
    assert!(skills_core::doctor(db).unwrap().library[0].behind_catalog);

    skills_core::upgrade(db, Some("rec-one".into())).unwrap();
    let body = fs::read_to_string(library_dir().join("rec-one").join("SKILL.md")).unwrap();
    assert!(body.contains("v2"));
}

#[test]
fn follow_on_sync_upgrades_and_rolls_back_as_one_batch() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(
        &home,
        "3".repeat(40).as_str(),
        &[("keep", true, "v1"), ("boom", true, "v1")],
    );
    skills_core::open(db, &["codex".into()], &["keep".into(), "boom".into()]).unwrap();

    write_catalog(
        &home,
        "4".repeat(40).as_str(),
        &[("keep", true, "v2"), ("boom", true, "v2")],
    );
    fs::remove_dir_all(home.join("catalog").join("boom")).unwrap();

    assert!(skills_core::sync(db, false).is_err());
    let keep = fs::read_to_string(library_dir().join("keep").join("SKILL.md")).unwrap();
    assert!(keep.contains("v1"), "自动跟上失败整笔回滚");
}

#[test]
fn local_draft_save_rolls_back_library_on_projection_failure() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    skills_core::open(db, &["codex".into()], &[]).unwrap();
    let src = home.join("draft-skill");
    write_skill(&src, "draft-skill", "original");
    skills_core::import_paths(db, &[src]).unwrap();
    assert_eq!(
        skills_core::doctor(db).unwrap().library[0].provenance,
        "local-draft"
    );

    let dest = SkillService::get_app_skills_dir(&AppType::Codex)
        .unwrap()
        .join("draft-skill");
    fs::remove_file(&dest).ok();
    fs::remove_dir_all(&dest).ok();
    fs::write(&dest, "blocked").unwrap();

    let err =
        skills_core::save_local_draft(db, "draft-skill", "changed-body").expect_err("blocked");
    assert!(!err.to_string().is_empty());
    let body = fs::read_to_string(library_dir().join("draft-skill").join("SKILL.md")).unwrap();
    assert!(body.contains("original"), "库内副本必须回滚");
    assert!(!body.contains("changed-body"));
}

#[test]
fn catalog_new_entries_do_not_enter_library_on_sync() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "5".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    write_catalog(
        &home,
        "6".repeat(40).as_str(),
        &[("rec-one", true, "rec"), ("new-one", true, "new")],
    );
    skills_core::sync(db, false).unwrap();
    let names: Vec<_> = skills_core::doctor(db)
        .unwrap()
        .library
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, vec!["rec-one"]);
}

#[test]
fn uninstall_rejects_unregistered_names_before_mutating_the_batch() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, &"1".repeat(40), &[("owned", true, "owned")]);
    skills_core::open(db, &["cursor".into()], &["owned".into()]).unwrap();
    let root = home.join(".cursor/skills");
    let foreign = library_dir().join("foreign");
    write_skill(&foreign, "foreign", "keep");
    let other = home.join("elsewhere");
    write_skill(&other, "other", "external");
    symlink_dir(&other, &root.join("foreign"));
    let marker = fs::read(marker_path(&home)).unwrap();
    let before = fs::read(foreign.join("SKILL.md")).unwrap();

    assert!(skills_core::uninstall(db, &["owned".into(), "foreign".into()]).is_err());
    assert_eq!(fs::read(foreign.join("SKILL.md")).unwrap(), before);
    assert_per_skill_link(&root.join("foreign"), &other);
    assert_per_skill_link(&root.join("owned"), &library_dir().join("owned"));
    assert_eq!(skills_core::doctor(db).unwrap().library[0].name, "owned");
    assert_eq!(fs::read(marker_path(&home)).unwrap(), marker);
}

#[test]
fn uninstall_rejects_retargeted_projections_and_changed_library_content() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, &"2".repeat(40), &[("demo", true, "original")]);
    skills_core::open(db, &["claude".into(), "cursor".into()], &["demo".into()]).unwrap();
    let owned = library_dir().join("demo");
    let claude = home.join(".claude/skills/demo");
    let cursor = home.join(".cursor/skills/demo");
    let previous = home.join("old-link");
    fs::rename(&cursor, &previous).unwrap();
    let other = home.join("other");
    write_skill(&other, "other", "external");
    symlink_dir(&other, &cursor);
    let names = ["demo".to_string()];
    assert!(skills_core::uninstall(db, &names).is_err());
    assert_per_skill_link(&cursor, &other);
    assert_per_skill_link(&claude, &owned);
    fs::rename(&cursor, home.join("user-link")).unwrap();
    fs::rename(&previous, &cursor).unwrap();

    let original = fs::read(owned.join("SKILL.md")).unwrap();
    fs::write(owned.join("SKILL.md"), "local edits").unwrap();
    assert!(skills_core::uninstall(db, &names).is_err());
    assert_eq!(
        fs::read_to_string(owned.join("SKILL.md")).unwrap(),
        "local edits"
    );
    assert_per_skill_link(&cursor, &owned);
    fs::write(owned.join("SKILL.md"), original).unwrap();
    skills_core::uninstall(db, &names).unwrap();
    assert!(skills_core::doctor(db).unwrap().library.is_empty());
    for path in [claude, cursor, owned] {
        assert_eq!(
            path.symlink_metadata().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
    assert_per_skill_link(&home.join("user-link"), &other);
}

#[test]
fn uninstall_rolls_back_members_and_links_when_marker_write_fails() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(
        &home,
        &"3".repeat(40),
        &[("one", true, "first"), ("two", true, "second")],
    );
    let names = ["one".to_string(), "two".to_string()];
    skills_core::open(db, &["cursor".into()], &names).unwrap();
    let marker = marker_path(&home);
    fs::rename(&marker, home.join("old-marker")).unwrap();
    fs::create_dir(&marker).unwrap();
    assert!(skills_core::uninstall(db, &names).is_err());
    let report = skills_core::doctor(db).unwrap();
    for name in &names {
        assert!(report.library.iter().any(|entry| entry.name == *name));
        let dir = library_dir().join(name);
        assert_eq!(
            fs::read(dir.join("SKILL.md")).unwrap(),
            fs::read(home.join("catalog").join(name).join("SKILL.md")).unwrap()
        );
        assert_per_skill_link(&home.join(".cursor/skills").join(name), &dir);
    }
}

#[test]
fn sync_keeps_owned_projection_symlink() {
    // Windows: replacing a directory symlink with remove_file is Access Denied.
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "5".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let dest = home.join(".codex").join("skills").join("rec-one");
    assert!(dest.symlink_metadata().unwrap().file_type().is_symlink());

    skills_core::sync(db, false).unwrap();
    assert!(dest.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(
        fs::canonicalize(&dest).unwrap(),
        fs::canonicalize(library_dir().join("rec-one")).unwrap()
    );
}

#[test]
fn open_adopts_chosen_field_symlink_and_rejects_other_foreign_links() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "6".repeat(40).as_str(), &[("rec-one", true, "rec")]);

    let external_checkout = home.join("external-checkout").join("field-linked");
    write_skill(&external_checkout, "field-linked", "from-external-checkout");
    let codex_skills = home.join(".codex").join("skills");
    fs::create_dir_all(&codex_skills).unwrap();
    let field_link = codex_skills.join("field-linked");
    symlink_dir(&external_checkout, &field_link);

    // An unselected foreign link in the same directory must remain untouched.
    let other_external = home.join("external-checkout").join("other-skill");
    write_skill(&other_external, "other-skill", "untouched-external");
    let other_link = codex_skills.join("other-skill");
    symlink_dir(&other_external, &other_link);

    // A broken symlink at another selected agent's projection destination is NOT
    // a scanned field source and must cause open to fail without unlinking it.
    let cursor_skills = home.join(".cursor").join("skills");
    fs::create_dir_all(&cursor_skills).unwrap();
    let broken_target = home.join("missing-foreign-target");
    let broken_link = cursor_skills.join("field-linked");
    symlink_dir(&broken_target, &broken_link);

    let err = skills_core::open(
        db,
        &["codex".into(), "cursor".into()],
        &["field-linked".into()],
    )
    .expect_err("foreign broken symlink at another projection destination must be rejected");
    assert!(err.to_string().contains("投影 symlink"));
    assert_eq!(read_link(&broken_link), broken_target);
    assert_eq!(read_link(&field_link), external_checkout);

    // Removing the broken foreign link lets first open adopt the chosen field symlink.
    remove_dir_link(&broken_link);
    skills_core::open(
        db,
        &["codex".into(), "cursor".into()],
        &["field-linked".into()],
    )
    .expect("first open must adopt chosen field symlink to external checkout");

    let lib_dir = library_dir().join("field-linked");
    assert_per_skill_link(&field_link, &lib_dir);
    assert_per_skill_link(&cursor_skills.join("field-linked"), &lib_dir);
    assert!(external_checkout.join("SKILL.md").is_file());
    assert_eq!(read_link(&other_link), other_external);
}

#[test]
fn sync_rejects_wrong_broken_and_foreign_projection_targets_without_deleting_them() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, &"a".repeat(40), &[("rec-one", true, "library")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let dest = home.join(".codex").join("skills").join("rec-one");
    let outside = home.join("outside-sentinel");
    write_skill(&outside, "outside", "do-not-delete");

    remove_dir_link(&dest);
    symlink_dir(&outside, &dest);
    assert!(skills_core::sync(db, false).is_err());
    assert_eq!(read_link(&dest), outside);
    assert!(outside.join("SKILL.md").is_file());

    remove_dir_link(&dest);
    let missing = home.join("missing-sentinel");
    symlink_dir(&missing, &dest);
    assert!(skills_core::sync(db, false).is_err());
    assert_eq!(read_link(&dest), missing);
    assert!(!missing.exists());

    remove_dir_link(&dest);
    write_skill(&dest, "rec-one", "foreign-copy");
    assert!(skills_core::sync(db, false).is_err());
    assert!(fs::read_to_string(dest.join("SKILL.md"))
        .unwrap()
        .contains("foreign-copy"));
    assert!(outside.join("SKILL.md").is_file());
}

#[test]
fn sync_rejects_a_broken_link_even_when_it_names_the_current_library_path() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, &"b".repeat(40), &[("rec-one", true, "library")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let library = SkillService::resolve_ssot_dir().join("rec-one");
    let backup = home.join("library-backup");
    fs::rename(&library, &backup).unwrap();
    let dest = home.join(".codex").join("skills").join("rec-one");
    assert!(!dest.exists());

    assert!(skills_core::sync(db, false).is_err());
    assert_eq!(read_link(&dest), library);
    assert!(!dest.exists());
    assert!(backup.join("SKILL.md").is_file());
}

#[test]
fn doctor_json_fields_are_stable() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "7".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let json = skills_core::doctor_json(db).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    for key in [
        "schema",
        "open",
        "follow_catalog",
        "catalog_ref",
        "in_use_agents",
        "library",
        "projections",
        "foreign",
        "broken",
        "duplicate",
        "legacy_writers_stopped",
        "reload",
    ] {
        assert!(v.get(key).is_some(), "missing doctor field {key}");
    }
    assert_eq!(v["library"][0]["provenance"], "catalog-managed");
    assert!(v["library"][0].get("behind_catalog").is_some());
    assert_eq!(v["projections"][0]["agent"], "codex");
    assert_eq!(v["legacy_writers_stopped"], serde_json::json!([]));
}

// Exercise the real pre-DB dispatch without setup(), which creates a DB itself.
fn platform_check(root: &Path, flags: &[&str], code: i32) -> serde_json::Value {
    let mut args = vec!["doctor", "--platform", "--json"];
    args.extend_from_slice(flags);
    platform_invocation(root, &args, code)
}

fn platform_invocation(root: &Path, flags: &[&str], code: i32) -> serde_json::Value {
    let home = root.join("empty-home");
    fs::create_dir_all(&home).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_cc-switch"))
        .current_dir(root)
        .env("HOME", &home)
        .env("CC_SWITCH_TEST_HOME", &home)
        .env("CC_SWITCH_CATALOG", root.join("wrong-catalog.yaml"))
        .env("PATH", &home) // no Git or external programs
        .arg("skills")
        .args(flags)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        fs::read_dir(home).unwrap().count(),
        0,
        "unexpected home write"
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["scope"], "platform_catalog");
    assert_eq!(json["execution_enabled"], false);
    assert!(!json.to_string().contains("private-sentinel"));
    json
}

#[test]
fn platform_doctor_offline_previews_only_declared_operations() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join("skills.yaml");
    let args = ["--catalog", "skills.yaml"];
    write_skill(&root.join("demo"), "demo", "private-sentinel");
    let skills = "skills:\n  - name: demo\n    recommended: true\n    source: {kind: self, path: demo}\n  - name: host-clean\n    recommended: false\n    source: {kind: git, repo: https://github.com/test/skills.git, revision: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, path: host-clean}\n";
    for (schema, prefix) in [
        (0, "repo: private-sentinel\nrevision: old\n"),
        (1, "schema: 1\n"),
        (2, "schema: 2\n"),
    ] {
        fs::write(&file, format!("{prefix}{skills}")).unwrap();
        let report = platform_check(root, &args, 0);
        assert_eq!(report["catalog_schema"], schema);
        assert_eq!(report["capabilities"], serde_json::json!([]));
    }
    let yaml = format!("schema: 2\n{skills}    capabilities:\n      - {{capability_id: host-clean.doctor, minimum_risk: R0, approval: none}}\n      - {{capability_id: host-clean.apply, minimum_risk: R3, approval: manual_plan}}\n");
    fs::write(&file, &yaml).unwrap();
    let report = platform_check(root, &args, 0);
    assert_eq!(report["status"], "ok");
    assert_eq!(report["skills"], 2);
    assert_eq!(report["recommended"], 1);
    assert_eq!(report["git_pins"], 1);
    assert_eq!(report["git_packages_verified"], false);
    let ops = &report["capabilities"];
    assert_eq!(ops[0]["sample"]["source"], "fixture");
    assert_eq!(ops[0]["executable"], false);
    assert_eq!(ops[1]["capability_id"], "host-clean.apply");
    assert_eq!(ops[1]["executable"], false);
    assert!(ops[1].get("sample").is_none());
    assert_eq!(platform_check(root, &args, 0), report);
    assert_eq!(fs::read_to_string(&file).unwrap(), yaml);
    for (from, to, code, reason) in [
        ("R3", "R2", 1, "policy_downgrade"),
        ("manual_plan", "confirm_once", 1, "policy_downgrade"),
        (
            "host-clean.apply",
            "private-sentinel",
            1,
            "unknown_capability",
        ),
        (
            "host-clean.apply",
            "host-clean.doctor",
            1,
            "duplicate_capability",
        ),
        (
            "approval: none",
            "command: private-sentinel, approval: none",
            2,
            "invalid_capabilities",
        ),
        ("schema: 2", "schema: 1", 2, "unknown_field"),
        ("test/skills.git", "test/./skills.git", 1, "invalid_git_pin"),
        ("path: host-clean", "path: other", 1, "invalid_identity"),
        (
            "path: host-clean",
            "path: x y/host-clean",
            1,
            "invalid_identity",
        ),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "0000000000000000000000000000000000000000",
            1,
            "invalid_git_pin",
        ),
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "main",
            1,
            "invalid_git_pin",
        ),
    ] {
        fs::write(&file, yaml.replace(from, to)).unwrap();
        let result = platform_check(root, &args, code);
        assert_eq!(result["reason"], reason);
        assert!(result.get("capabilities").is_none());
    }
}

#[test]
fn platform_doctor_enforces_r1_and_r2_approval_floors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join("skills.yaml");
    let args = ["--catalog", "skills.yaml"];
    for (risk, approval, code) in [
        ("R1", "none", 1),
        ("R2", "explicit_scope", 1),
        ("R1", "explicit_scope", 0),
        ("R2", "confirm_once", 0),
    ] {
        fs::write(
            &file,
            format!(
                "schema: 2\nskills:\n  - name: host-clean\n    recommended: false\n    source: {{kind: git, repo: https://github.com/test/skills.git, revision: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, path: host-clean}}\n    capabilities:\n      - {{capability_id: host-clean.doctor, minimum_risk: {risk}, approval: {approval}}}\n"
            ),
        )
        .unwrap();
        let report = platform_check(root, &args, code);
        if code == 0 {
            assert_eq!(report["capabilities"][0]["minimum_risk"], risk);
            assert_eq!(report["capabilities"][0]["approval"], approval);
            assert_eq!(report["capabilities"][0]["executable"], false);
        } else {
            assert_eq!(report["reason"], "policy_downgrade");
            assert!(report.get("capabilities").is_none());
        }
        assert_eq!(report["execution_enabled"], false);
    }
}

#[test]
fn platform_doctor_rejects_misordered_flags_without_initializing_home() {
    let temp = tempfile::tempdir().unwrap();
    for flags in [
        &["--platform", "doctor", "--json", "--catalog", "missing"][..],
        &["sync", "--platform"],
        &["--catalog=wrong", "doctor"],
    ] {
        let report = platform_invocation(temp.path(), flags, 2);
        assert_eq!(report["reason"], "expected_platform_json_catalog");
    }
}

#[test]
fn platform_doctor_rejects_unsorted_v1_and_legacy_top_level_fields() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join("skills.yaml");
    let args = ["--catalog", "skills.yaml"];
    write_skill(&root.join("alpha"), "alpha", "alpha");
    write_skill(&root.join("zeta"), "zeta", "zeta");
    fs::write(
        &file,
        "schema: 1\nskills:\n  - name: zeta\n    recommended: false\n    source: {kind: self, path: zeta}\n  - name: alpha\n    recommended: false\n    source: {kind: self, path: alpha}\n",
    )
    .unwrap();
    let report = platform_check(root, &args, 1);
    assert_eq!(report["status"], "blocked");
    assert_eq!(report["reason"], "unsorted_skills");

    for legacy_field in [
        "repo: https://github.com/test/skills.git",
        "revision: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        fs::write(
            &file,
            format!(
                "schema: 1\n{legacy_field}\nskills:\n  - name: alpha\n    recommended: false\n    source: {{kind: self, path: alpha}}\n"
            ),
        )
        .unwrap();
        let report = platform_check(root, &args, 2);
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["reason"], "unknown_field");
    }
}

#[test]
fn platform_doctor_classifies_package_format_identity_and_availability() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let args = ["--catalog", "skills.yaml"];
    fs::create_dir(root.join("demo")).unwrap();
    fs::write(root.join("skills.yaml"), "schema: 1\nskills:\n  - name: demo\n    recommended: false\n    source: {kind: self, path: demo}\n").unwrap();
    for (delimiter, code) in [
        ("---oops\n", 2),
        ("----\n", 2),
        ("---", 0),
        ("---\nbody", 0),
    ] {
        fs::write(
            root.join("demo/SKILL.md"),
            format!("---\nname: demo\ndescription: hello\n{delimiter}"),
        )
        .unwrap();
        let report = platform_check(root, &args, code);
        if code != 0 {
            assert_eq!(report["status"], "blocked");
            assert_eq!(report["reason"], "invalid_package");
        }
    }
    for (body, code, status, reason) in [
        (
            "---\nname: demo\ndescription: [\n---\n",
            2,
            "blocked",
            "invalid_package",
        ),
        ("---\nname: demo\n---\n", 2, "blocked", "invalid_package"),
        (
            "---\nname: other\ndescription: private-sentinel\n---\n",
            1,
            "blocked",
            "invalid_identity",
        ),
    ] {
        fs::write(root.join("demo/SKILL.md"), body).unwrap();
        let report = platform_check(root, &args, code);
        assert_eq!(report["status"], status);
        assert_eq!(report["reason"], reason);
    }

    fs::remove_file(root.join("demo/SKILL.md")).unwrap();
    let report = platform_check(root, &args, 2);
    assert_eq!(report["status"], "unverified");
    assert_eq!(report["reason"], "package_unavailable");
    fs::remove_dir(root.join("demo")).unwrap();
    let report = platform_check(root, &args, 2);
    assert_eq!(report["status"], "unverified");
    assert_eq!(report["reason"], "package_unavailable");
}

#[test]
fn platform_doctor_fails_closed_before_db_and_redacts_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let args = ["--catalog", "skills.yaml"];
    assert_eq!(platform_check(root, &[], 2)["status"], "blocked");
    assert_eq!(platform_check(root, &args, 2)["status"], "unverified");
    write_skill(&root.join("demo"), "demo", "private-sentinel");
    let skill = "  - name: demo\n    recommended: false\n    source: {kind: self, path: demo}\n";
    for (input, code, reason) in [
        ("schema: 1\nskills: []".into(), 2, "empty_catalog"),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("    recommended: false\n", "")
            ),
            2,
            "missing_or_invalid_field",
        ),
        (
            format!("schema: 1\nskills:\n{}", skill.replace(", path: demo", "")),
            2,
            "missing_or_invalid_field",
        ),
        (
            format!("schema: 1\nskills:\n{}", skill.replace("demo", "Demo")),
            1,
            "invalid_identity",
        ),
        (
            "schema: 2\nskills: [private-sentinel".into(),
            2,
            "invalid_yaml",
        ),
        (
            format!("schema: null\nskills:\n{skill}"),
            2,
            "unsupported_schema",
        ),
        (
            format!("schema: 1\nskills:\n{skill}{skill}"),
            1,
            "invalid_or_duplicate_name",
        ),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("name: demo", "name: other")
            ),
            1,
            "invalid_identity",
        ),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("path: demo", "path: ../demo")
            ),
            1,
            "unsafe_path",
        ),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("path: demo", "path: /private-sentinel")
            ),
            1,
            "invalid_identity",
        ),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("kind: self", "kind: shell")
            ),
            1,
            "unknown_source",
        ),
        (
            format!(
                "schema: 1\nskills:\n{}",
                skill.replace("kind: self", "kind: self, extra: private-sentinel")
            ),
            2,
            "unknown_field",
        ),
    ] {
        fs::write(root.join("skills.yaml"), input).unwrap();
        let report = platform_check(root, &args, code);
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["reason"], reason);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root, root.join("demo/link")).unwrap();
        fs::write(
            root.join("skills.yaml"),
            format!("schema: 1\nskills:\n{skill}"),
        )
        .unwrap();
        assert_eq!(platform_check(root, &args, 1)["reason"], "unsafe_package");
    }
}

#[test]
fn cli_doctor_and_closed_install_exit_codes() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "8".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    let _ = db;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = skills_core::run_cli(
        &["skills".into(), "doctor".into(), "--json".into()],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(v["open"], false);

    stdout.clear();
    let code = skills_core::run_cli(
        &["skills".into(), "install".into(), "rec-one".into()],
        &mut stdout,
        &mut stderr,
    );
    assert_ne!(code, 0);

    stdout.clear();
    let code = skills_core::run_cli(
        &[
            "skills".into(),
            "open".into(),
            "--agent".into(),
            "codex".into(),
            "--skill".into(),
            "rec-one".into(),
        ],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(
        skills_core::doctor(&create_test_state().unwrap().db)
            .unwrap()
            .open
    );
}

#[test]
fn cli_legacy_platform_tokens_remain_positional_arguments() {
    let (_guard, home, state) = setup();
    write_catalog(
        &home,
        &"a".repeat(40),
        &[
            ("--catalog", true, "catalog-v1"),
            ("--platform", false, "platform-v1"),
        ],
    );
    let invoke = |args: &[&str]| {
        let args = args
            .iter()
            .map(|arg| (*arg).to_string())
            .collect::<Vec<_>>();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = skills_core::run_cli(&args, &mut stdout, &mut stderr);
        (code, stdout, stderr)
    };

    let (code, stdout, stderr) =
        invoke(&["skills", "open", "--agent", "codex", "--skill", "--catalog"]);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    assert!(skills_core::doctor(&state.db)
        .unwrap()
        .library
        .iter()
        .any(|skill| skill.name == "--catalog"));

    let (code, stdout, stderr) = invoke(&["skills", "install", "--platform"]);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    assert!(skills_core::doctor(&state.db)
        .unwrap()
        .library
        .iter()
        .any(|skill| skill.name == "--platform"));

    write_catalog(
        &home,
        &"b".repeat(40),
        &[
            ("--catalog", true, "catalog-v2"),
            ("--platform", false, "platform-v2"),
        ],
    );
    let (code, stdout, stderr) = invoke(&["skills", "upgrade", "--platform"]);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    let upgraded = fs::read_to_string(library_dir().join("--platform/SKILL.md")).unwrap();
    assert!(upgraded.contains("platform-v2"));

    let (code, stdout, stderr) = invoke(&["skills", "uninstall", "--catalog"]);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    assert!(!skills_core::doctor(&state.db)
        .unwrap()
        .library
        .iter()
        .any(|skill| skill.name == "--catalog"));

    let (code, stdout, stderr) = invoke(&["skills", "import", "--platform"]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(stderr.contains("SKILL.md"), "{stderr}");
    assert!(stderr.contains("--platform"), "{stderr}");
    assert!(!stderr.contains("expected_platform_json_catalog"));
}

#[test]
fn pi_in_use_follows_library() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "9".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["pi".into()], &["rec-one".into()]).unwrap();
    let dest = SkillService::get_app_skills_dir(&AppType::Pi)
        .unwrap()
        .join("rec-one");
    assert!(dest.exists());
    assert_eq!(
        read_link(&dest).canonicalize().unwrap(),
        library_dir().join("rec-one").canonicalize().unwrap()
    );
}

#[test]
fn rejects_path_escape_skill_name() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "a".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &[]).unwrap();
    let err = skills_core::install(db, &["../pwned".into()]).expect_err("escape");
    assert!(err.to_string().contains("非法"));
}

#[test]
fn install_does_not_overwrite_divergent_local_draft() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "b".repeat(40).as_str(), &[("shared", true, "shelf")]);
    skills_core::open(db, &["codex".into()], &[]).unwrap();
    let draft = home.join("shared");
    write_skill(&draft, "shared", "local-copy");
    skills_core::import_paths(db, &[draft]).unwrap();
    let err = skills_core::install(db, &["shared".into()]).expect_err("no overwrite");
    assert!(err.to_string().contains("local-draft"));
    let body = fs::read_to_string(library_dir().join("shared").join("SKILL.md")).unwrap();
    assert!(body.contains("local-copy"));
}

#[test]
fn dirty_catalog_managed_fails_closed_on_sync() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "c".repeat(40).as_str(), &[("rec-one", true, "v1")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    fs::write(
        library_dir().join("rec-one").join("SKILL.md"),
        "---\nname: rec-one\ndescription: dirty\n---\ndirty\n",
    )
    .unwrap();
    write_catalog(&home, "d".repeat(40).as_str(), &[("rec-one", true, "v2")]);
    let err = skills_core::sync(db, false).expect_err("dirty");
    assert!(err.to_string().contains("改脏"));
    let body = fs::read_to_string(library_dir().join("rec-one").join("SKILL.md")).unwrap();
    assert!(body.contains("dirty"));
}

#[test]
fn reopen_ingest_keeps_leftover_library_when_src_is_projection() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_catalog(&home, "e".repeat(40).as_str(), &[("rec-one", true, "rec")]);
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    skills_core::agents_remove(db, "codex").unwrap();
    skills_core::open(db, &["codex".into()], &["rec-one".into()]).unwrap();
    let body = fs::read_to_string(library_dir().join("rec-one").join("SKILL.md")).unwrap();
    assert!(body.contains("rec"));
    assert_eq!(
        skills_core::doctor(db).unwrap().library[0].provenance,
        "local-draft"
    );
}

#[test]
fn open_cursor_leaves_claude_foreign_untouched() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".cursor").join("skills").join("keep"),
        "keep",
        "keep-body",
    );
    write_skill(
        &home.join(".claude").join("skills").join("foreign"),
        "foreign",
        "leave-me",
    );
    skills_core::open(db, &["cursor".into()], &["keep".into()]).unwrap();
    assert!(home
        .join(".claude")
        .join("skills")
        .join("foreign")
        .join("SKILL.md")
        .is_file());
    assert_not_dir_symlink(&home.join(".claude").join("skills"));
}

#[test]
fn open_claude_keeps_foreign_sibling() {
    let (_guard, home, state) = setup();
    let db = &*state.db;
    write_skill(
        &home.join(".claude").join("skills").join("keep"),
        "keep",
        "keep-body",
    );
    write_skill(
        &home.join(".claude").join("skills").join("foreign"),
        "foreign",
        "leave-me",
    );
    skills_core::open(db, &["claude".into()], &["keep".into()]).unwrap();
    let lib = library_dir().join("keep");
    let claude_root = SkillService::get_app_skills_dir(&AppType::Claude).unwrap();
    assert_not_dir_symlink(&claude_root);
    assert_per_skill_link(&claude_root.join("keep"), &lib);
    assert!(claude_root.join("foreign").join("SKILL.md").is_file());
}

struct GitFixture {
    root: PathBuf,
    previous_config: Option<std::ffi::OsString>,
}

impl GitFixture {
    fn new(home: &Path) -> Self {
        let root = home.join(format!("git-source-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let config = home.join("git-fixture.config");
        fs::write(
            &config,
            format!(
                "[url \"file://{}\"]\n    insteadOf = https://github.com/test/skills.git\n",
                root.display()
            ),
        )
        .unwrap();
        let previous_config = std::env::var_os("GIT_CONFIG_GLOBAL");
        std::env::set_var("GIT_CONFIG_GLOBAL", config);
        let fixture = Self {
            root,
            previous_config,
        };
        fixture.git(&["init", "--quiet"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(&self.root)
            .args([
                "-c",
                "user.name=Skills Test",
                "-c",
                "user.email=skills@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn commit(&self, body: &str) -> String {
        write_skill(&self.root.join("host-clean"), "host-clean", body);
        self.git(&["add", "."]);
        self.git(&["commit", "--quiet", "-m", body]);
        self.git(&["rev-parse", "HEAD"])
    }
}

impl Drop for GitFixture {
    fn drop(&mut self) {
        match &self.previous_config {
            Some(value) => std::env::set_var("GIT_CONFIG_GLOBAL", value),
            None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
        }
    }
}

fn git_catalog(home: &Path, revision: &str, path: &str) {
    let file = home.join("git-catalog.yaml");
    fs::write(&file, format!("schema: 1\nrevision: catalog-version\nskills:\n  - name: host-clean\n    recommended: false\n    source:\n      kind: git\n      repo: https://github.com/test/skills.git\n      revision: {revision}\n      path: {path}\n")).unwrap();
    std::env::set_var("CC_SWITCH_CATALOG", file);
}

#[test]
fn git_catalog_pins_commit_promotes_matching_draft_and_follows_new_revision() {
    let (_guard, home, state) = setup();
    let fixture = GitFixture::new(&home);
    let first = fixture.commit("version-one");
    let second = fixture.commit("version-two");
    git_catalog(&home, &first, "host-clean");
    skills_core::open(&state.db, &["codex".into()], &[]).unwrap();
    skills_core::sync(&state.db, true).unwrap();
    assert!(
        !home.join(".cc-switch/catalog-sources").exists(),
        "read-only checks must not fetch"
    );

    let draft = home.join("host-clean");
    write_skill(&draft, "host-clean", "version-one");
    skills_core::import_paths(&state.db, &[draft]).unwrap();
    let installed = library_dir().join("host-clean");
    fs::create_dir(installed.join("__pycache__")).unwrap();
    fs::write(
        installed.join("__pycache__/generated.pyc"),
        "runtime artifact",
    )
    .unwrap();
    skills_core::install(&state.db, &["host-clean".into()]).unwrap();
    let report = skills_core::doctor(&state.db).unwrap();
    assert_eq!(report.library[0].provenance, "catalog-managed");
    assert!(fs::read_to_string(installed.join("SKILL.md"))
        .unwrap()
        .contains("version-one"));

    git_catalog(&home, &second, "host-clean");
    assert!(skills_core::doctor(&state.db).unwrap().library[0].behind_catalog);
    skills_core::follow_catalog(&state.db, false).unwrap();
    skills_core::sync(&state.db, false).unwrap();
    assert!(fs::read_to_string(installed.join("SKILL.md"))
        .unwrap()
        .contains("version-one"));
    skills_core::follow_catalog(&state.db, true).unwrap();
    skills_core::sync(&state.db, false).unwrap();
    assert!(fs::read_to_string(installed.join("SKILL.md"))
        .unwrap()
        .contains("version-two"));
    assert!(!skills_core::doctor(&state.db).unwrap().library[0].behind_catalog);
}

#[test]
fn git_catalog_rejects_floating_revision_escape_missing_and_mismatched_skills() {
    let (_guard, home, state) = setup();
    let fixture = GitFixture::new(&home);
    let revision = fixture.commit("version-one");
    skills_core::open(&state.db, &["codex".into()], &[]).unwrap();
    for (rev, path) in [
        ("main", "host-clean"),
        (&revision, "../outside"),
        (&revision, "missing"),
    ] {
        git_catalog(&home, rev, path);
        assert!(skills_core::install(&state.db, &["host-clean".into()]).is_err());
        assert!(skills_core::doctor(&state.db).unwrap().library.is_empty());
    }
    write_skill(&fixture.root.join("wrong"), "different-name", "wrong");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "--quiet", "-m", "wrong-name"]);
    git_catalog(&home, &fixture.git(&["rev-parse", "HEAD"]), "wrong");
    assert!(skills_core::install(&state.db, &["host-clean".into()]).is_err());
    assert!(skills_core::doctor(&state.db).unwrap().library.is_empty());
}

#[test]
fn git_catalog_rejects_ignored_files_in_cached_package() {
    let (_guard, home, state) = setup();
    let fixture = GitFixture::new(&home);
    fs::write(fixture.root.join(".gitignore"), "ignored.py\n").unwrap();
    let revision = fixture.commit("version-one");
    git_catalog(&home, &revision, "host-clean");
    skills_core::open(&state.db, &["codex".into()], &[]).unwrap();
    skills_core::install(&state.db, &["host-clean".into()]).unwrap();
    let cache = fs::read_dir(home.join(".cc-switch/catalog-sources"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(&revision);
    fs::write(cache.join("host-clean/ignored.py"), "unexpected payload").unwrap();
    assert!(skills_core::install(&state.db, &["host-clean".into()]).is_err());
    assert!(!library_dir().join("host-clean/ignored.py").exists());
}

#[cfg(unix)]
#[test]
fn git_catalog_rejects_symlink_payload_before_installation() {
    let (_guard, home, state) = setup();
    let fixture = GitFixture::new(&home);
    fixture.commit("version-one");
    std::os::unix::fs::symlink("/etc/passwd", fixture.root.join("host-clean/secret")).unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "--quiet", "-m", "symlink"]);
    git_catalog(&home, &fixture.git(&["rev-parse", "HEAD"]), "host-clean");
    skills_core::open(&state.db, &["codex".into()], &[]).unwrap();
    assert!(skills_core::install(&state.db, &["host-clean".into()]).is_err());
    assert!(skills_core::doctor(&state.db).unwrap().library.is_empty());
}
