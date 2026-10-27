//! XMP sidecar commands: save/read metadata to/from files, sidecar preferences.

use lightcraft_catalog::Op;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_selection, str_param};
use crate::sidecar::SidecarNaming;
use crate::{Result, Session};

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    let mut written = Vec::new();
    let mut merged = Vec::new();
    let mut backups = Vec::new();
    let mut failed = Vec::new();
    let owners = crate::sidecar::StemOwners::of(&s.catalog);
    for id in s.targets(p) {
        match s.save_sidecar_with(id, &owners) {
            Ok(r) => {
                let path = r.path.display().to_string();
                if r.merged {
                    merged.push(path.clone());
                }
                if let Some(b) = r.backup {
                    backups.push(json!({"path": path, "backup": b.display().to_string()}));
                }
                written.push(path);
            }
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    Ok(json!({"written": written, "merged": merged, "backups": backups, "failed": failed}))
}

/// Whether applying `op` (from [`Session::read_sidecar_op`]) would change its photo.
fn changes_photo(s: &Session, op: &Op) -> bool {
    let differs = |id: &lightcraft_catalog::PhotoId, f: &dyn Fn(&lightcraft_catalog::Photo) -> bool| s.catalog.photo(*id).is_some_and(|p| f(p));
    match op {
        Op::Batch { ops } => ops.iter().any(|o| changes_photo(s, o)),
        Op::SetRating { id, rating } => differs(id, &|p| p.rating != *rating),
        Op::SetFlag { id, flag } => differs(id, &|p| p.flag != *flag),
        Op::SetLabel { id, label } => differs(id, &|p| p.label != *label),
        Op::SetMeta { id, meta } => differs(id, &|p| p.meta != **meta),
        Op::SetCaptured { id, captured } => differs(id, &|p| p.captured != *captured),
        Op::SetDevelop { id, settings, .. } => differs(id, &|p| *p.develop != **settings),
        // the history step only comes with a changed `SetDevelop`
        _ => false,
    }
}

fn read(s: &mut Session, p: &Value) -> Result<Value> {
    // `onlyChanged` is for a caller that re-reads sidecars on a schedule (the Android app's folder
    // library): photos whose sidecar says what the catalog already has are left alone (no undo
    // step, no log records), and the changes read are not written back, so a sidecar another app
    // or a sync tool just touched isn't rewritten (and touched again) by auto-write.
    let only_changed = p.get("onlyChanged").and_then(Value::as_bool).unwrap_or(false);
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut unchanged = Vec::new();
    let mut failed = Vec::new();
    for id in s.targets(p) {
        match s.read_sidecar_op(id) {
            Ok(Some((op, from))) => {
                if only_changed && !changes_photo(s, &op) {
                    unchanged.push(json!({"id": id.0, "from": from.display().to_string()}));
                    continue;
                }
                ops.push(op);
                read.push(json!({"id": id.0, "from": from.display().to_string()}));
            }
            Ok(None) => failed.push(json!({"id": id.0, "error": "no XMP sidecar or embedded XMP"})),
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    if !ops.is_empty() {
        s.skip_auto_write = only_changed;
        s.commit("Read Metadata from File", Op::Batch { ops })?;
    }
    if only_changed {
        return Ok(json!({"read": read, "unchanged": unchanged, "failed": failed}));
    }
    Ok(json!({"read": read, "failed": failed}))
}

fn sidecar_paths(s: &mut Session, p: &Value) -> Result<Value> {
    let ids = p.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(lightcraft_catalog::PhotoId).collect::<Vec<_>>());
    let paths: Vec<Value> = s
        .sidecar_paths(ids.as_deref())
        .into_iter()
        .map(|(id, path, exists)| json!({"id": id.0, "path": path.display().to_string(), "exists": exists}))
        .collect();
    Ok(json!({"paths": paths}))
}

fn prefs(s: &mut Session, p: &Value) -> Result<Value> {
    if let Some(a) = p.get("autoWrite").and_then(Value::as_bool) {
        s.xmp.auto_write = a;
    }
    if let Some(n) = str_param(p, "naming") {
        s.xmp.naming = match n {
            "stem" => SidecarNaming::Stem,
            "full" => SidecarNaming::Full,
            other => return Err(bad("library.xmpPreferences", format!("unknown naming `{other}` (stem|full)"))),
        };
    }
    if p.as_object().is_some_and(|o| !o.is_empty()) {
        s.save_prefs()?;
    }
    Ok(serde_json::to_value(s.xmp).unwrap_or_default())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.saveMetadataToFile",
            "Save Metadata to File",
            ["Photo"],
            Some("Cmd+S"),
            "{ids?} — writes each photo's XMP sidecar (metadata + develop settings) next to the original, merged into an existing one (other apps' data kept; an unreadable one is backed up first) → {written: [path], merged: [path], backups: [{path, backup}], failed}",
            has_selection,
            save
        ),
        cmd!(
            "photo.readMetadataFromFile",
            "Read Metadata from File",
            ["Photo"],
            None,
            "{ids?, onlyChanged?: bool (skip photos the sidecar doesn't change, and don't write the changes back)} — reads each photo's XMP sidecar (or a raw/DNG's embedded XMP): metadata and develop settings, one undo step → {read, failed} (+ unchanged with onlyChanged)",
            always,
            read
        ),
        cmd!(
            query "photo.sidecarPaths",
            "Sidecar Paths",
            [],
            None,
            "{ids?: photo ids (default: every photo that is not a virtual copy)} → {paths: [{id, path, exists}]} — where each photo's XMP sidecar is (or would be written): the path the library's naming picks, in which a stem sidecar that a raw+JPEG partner owns becomes `<file>.xmp`. `exists` is whether that or the other naming's file is there now",
            always,
            sidecar_paths
        ),
        cmd!(
            "library.xmpPreferences",
            "XMP Sidecar Preferences",
            [],
            None,
            "{autoWrite?: bool, naming?: stem (IMG_1.xmp, default) | full (IMG_1.CR3.xmp)} → current preferences (saved with the library)",
            always,
            prefs
        ),
        cmd!("library.toggleAutoWriteXmp", "Automatically Write Changes into XMP", ["File"], None, "{} → {autoWrite}", always, |s, _| {
            let on = !s.xmp.auto_write;
            prefs(s, &json!({"autoWrite": on}))
        }),
    ]
}
