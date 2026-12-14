use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use crate::program::{Program, Source, modules};

#[derive(Default)]
pub struct Workspace {
    roots: Vec<PathBuf>,
    pub open: HashMap<PathBuf, Source>,
    disk: HashMap<PathBuf, (SystemTime, u64, Source)>,
    active: Option<(Instant, Rc<Program>)>,
    project: Option<(Instant, Rc<Program>)>,
}

impl Workspace {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            ..Default::default()
        }
    }

    pub fn invalidate(&mut self) {
        self.active = None;
        self.project = None;
    }

    pub fn update(&mut self, path: PathBuf, text: &str) {
        let source = Source::new(text);
        // Keep file IDs and import edges stable for edits inside a module.
        for snapshot in [&mut self.active, &mut self.project] {
            if let Some((_, graph)) = snapshot
                && let Some(program) = Rc::get_mut(graph)
                && let Some(i) = program.find(&path)
                && program.files[i]
                    .module
                    .imports
                    .iter()
                    .map(|i| &i.path)
                    .eq(source.module.imports.iter().map(|i| &i.path))
            {
                program.files[i].module = source.module.clone();
                program.files[i].text = source.text.clone();
            } else {
                *snapshot = None;
            }
        }
        self.open.insert(path, source);
    }

    fn source(&mut self, path: &Path) -> Option<Source> {
        if let Some(source) = self.open.get(path) {
            return Some(source.clone());
        }
        let meta = path.metadata().ok()?;
        let modified = meta.modified().ok()?;
        if let Some((time, size, source)) = self.disk.get(path)
            && *time == modified
            && *size == meta.len()
        {
            return Some(source.clone());
        }
        let source = Source::new(&std::fs::read_to_string(path).ok()?);
        self.disk
            .insert(path.to_owned(), (modified, meta.len(), source.clone()));
        Some(source)
    }

    pub fn program(&mut self, std: Option<&Path>, project: bool) -> Rc<Program> {
        let saved = if project { &self.project } else { &self.active };
        // Clients without file watchers still pick up external edits.
        if let Some((time, program)) = saved
            && time.elapsed() < Duration::from_secs(1)
        {
            return program.clone();
        }
        let mut roots: Vec<_> = self.open.keys().cloned().collect();
        if project {
            for root in &self.roots {
                roots.extend(modules(root));
            }
        }
        roots.sort();
        roots.dedup();
        let program = Rc::new(Program::build(&roots, std, |p| self.source(p)));
        let saved = if project {
            &mut self.project
        } else {
            &mut self.active
        };
        *saved = Some((Instant::now(), program.clone()));
        program
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_reuse_unchanged_files_and_relink_changed_imports() {
        let root = std::env::temp_dir().join(format!("zeru-index-{}", std::process::id()));
        let std = root.join("std");
        std::fs::create_dir_all(&std).unwrap();
        std::fs::write(std.join("builtin.zr"), "pub const N = 1;").unwrap();
        let other = root.join("other.zr");
        std::fs::write(&other, "pub fn other() {}").unwrap();
        let mut ws = Workspace::new(vec![root.clone()]);
        let main = root.join("main.zr");
        ws.update(main.clone(), "fn main() {}");
        let p = ws.program(Some(&std), false);
        assert!(p.find(&other).is_none());
        let prelude = p.files[p.prelude.unwrap()].module.clone();
        let original = Rc::as_ptr(&p);
        drop(p);
        ws.update(main.clone(), "fn main() { return; }");
        assert_eq!(original, Rc::as_ptr(&ws.program(Some(&std), false)));
        ws.update(main.clone(), "import other; fn main() { other::other(); }");
        let p = ws.program(Some(&std), false);
        assert!(Rc::ptr_eq(&prelude, &p.files[p.prelude.unwrap()].module));
        assert_eq!(p.files[p.find(&main).unwrap()].imports, [p.find(&other)]);
        std::fs::write(&other, "pub fn changed() {}").unwrap();
        ws.invalidate();
        let p = ws.program(Some(&std), true);
        assert!(p.top_item(p.find(&other).unwrap(), "changed").is_some());
        std::fs::remove_dir_all(root).unwrap();
    }
}
