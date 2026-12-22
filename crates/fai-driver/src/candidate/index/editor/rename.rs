//! Validate speculative changes through the same Fai compiler. The session's
//! authoritative inputs and the client's current index remain unchanged.

use std::collections::BTreeMap;
use std::sync::Arc;

use fai_db::SourceFile;
use fai_ide::repr::Location;
use fai_ide::{RenameError, RenameTarget};
use fai_span::SourceId;

use super::super::{Analysis, Document, Range, Request, Update};
use crate::candidate::transport::with_overlays;

fn renamed(key: &str, old: &str, new: &str) -> String {
    if key == old {
        new.to_owned()
    } else if let Some(suffix) = key.strip_prefix(old).filter(|s| s.starts_with("$local$")) {
        format!("{new}{suffix}")
    } else {
        key.to_owned()
    }
}

fn same_bindings(before: &Document, after: &Document, old: &str, new: &str) -> bool {
    before.root == after.root
        && before.definitions.len() == after.definitions.len()
        && before
            .constructors
            .iter()
            .map(|v| renamed(&v.0, old, new))
            .eq(after.constructors.iter().map(|v| v.0.clone()))
        && before.definitions.iter().zip(&after.definitions).all(|(a, b)| {
            renamed(&a.key, old, new) == b.key
                && a.locals
                    .iter()
                    .map(|l| renamed(&l.1, old, new))
                    .eq(b.locals.iter().map(|l| l.1.clone()))
                && a.references
                    .iter()
                    .map(|r| renamed(&r.2, old, new))
                    .eq(b.references.iter().map(|r| r.2.clone()))
        })
}

impl Analysis<'_> {
    fn speculative(
        &self,
        edits: &BTreeMap<SourceId, String>,
    ) -> Option<BTreeMap<SourceId, Arc<Document>>> {
        let files = self.session.user_files();
        let mut job = Request::new("describe", &files);
        job.known = self.index.files.values().map(|doc| doc.digest.as_str()).collect();
        let mut result = with_overlays(self.session, job, edits).ok()?;
        if result.data["ok"] != true {
            return None;
        }
        let docs: Vec<Update> = serde_json::from_value(result.data["documents"].take()).ok()?;
        let mut changed = BTreeMap::new();
        for update in docs {
            if update.0.starts_with('\0') {
                continue;
            }
            let id = self.source(result.file(&update.0).ok()?);
            let doc = update.resolve(self.index.files.get(&id)).ok()?;
            if changed.insert(id, doc).is_some() {
                return None;
            }
        }
        Some(changed)
    }

    /// Validate the selected token before exposing a rename affordance.
    #[must_use]
    pub fn prepare_rename(&self, file: SourceFile, at: u32) -> Option<RenameTarget> {
        let id = self.source(file);
        let hit = self.occurrence(id, at)?;
        let db = self.session.db();
        let provider =
            self.index.definitions.get(hit.key).or_else(|| self.index.constructors.get(hit.key));
        if let Some(&(source, _)) = provider {
            let defining = db.source_file(source)?;
            if defining.is_std(db) || self.session.is_read_only(defining) {
                return None;
            }
        } else {
            let mut locals = self
                .file(id)
                .definitions
                .iter()
                .flat_map(|def| &def.locals)
                .filter(|local| local.1 == hit.key)
                .peekable();
            if locals.peek().is_none() || !locals.all(|local| local.5) {
                return None;
            }
        }
        if !self.file(id).tokens.iter().any(|(range, kind)| {
            *range == hit.range && matches!(kind.as_str(), "LowerIdent" | "UpperIdent")
        }) {
            return None;
        }
        Some(RenameTarget { span: self.span(id, hit.range)?, name: hit.name.to_owned() })
    }

    /// Return token edits only if every original occurrence keeps its binding.
    pub fn rename(
        &self,
        file: SourceFile,
        at: u32,
        name: &str,
    ) -> Result<Vec<Location>, RenameError> {
        let old = self.prepare_rename(file, at).ok_or(RenameError::NotRenameable)?;
        let hit = self.occurrence(self.source(file), at).ok_or(RenameError::NotRenameable)?;
        if name.is_empty()
            || matches!(name, "_" | "true" | "false")
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || name.as_bytes()[0].is_ascii_digit()
            || name.as_bytes()[0].is_ascii_uppercase()
                != self.index.constructors.contains_key(hit.key)
        {
            return Err(RenameError::InvalidName);
        }
        if old.name == name {
            return Ok(vec![]);
        }
        let sites = self.uses(hit.key, true, true);
        let mut edits = BTreeMap::new();
        for site in sites.iter().rev() {
            let span = &site.span;
            let text = self.text(span.source).ok_or(RenameError::NotRenameable)?;
            if Range(span.byte_start, span.byte_end).text(text) != Some(&old.name) {
                return Err(RenameError::NotRenameable);
            }
            let copy = edits.entry(span.source).or_insert_with(|| text.to_owned());
            copy.replace_range(span.byte_start as usize..span.byte_end as usize, name);
        }
        let replacement = if hit.key.contains("$local$") {
            hit.key.to_owned()
        } else {
            let (parent, _) = hit.key.rsplit_once('.').ok_or(RenameError::NotRenameable)?;
            format!("{parent}.{name}")
        };
        let checked = self.speculative(&edits).ok_or(RenameError::ResolutionChanged)?;
        for (&id, before) in &self.index.files {
            if !before.path.starts_with('\0')
                && !checked
                    .get(&id)
                    .is_some_and(|after| same_bindings(before, after, hit.key, &replacement))
            {
                return Err(RenameError::ResolutionChanged);
            }
        }
        Ok(sites)
    }
}
