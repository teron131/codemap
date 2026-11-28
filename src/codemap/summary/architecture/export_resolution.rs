//! Resolves each name a surface file exports to the module that defines it, following TypeScript re-exports and Python package imports.

use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{dirname, join};
use crate::regex_utils::JsRegex;
use crate::text_utils::{js_trim, read_text_lossy};

use super::source_context::SourceContext;

#[derive(Debug, Clone, PartialEq)]
pub struct ExportGroup {
    pub origin: String,
    pub names: Vec<String>,
}

/// Groups the names `file` exports by their defining module, in discovery order.
pub fn export_groups(source: &SourceContext, file: &str) -> Vec<ExportGroup> {
    let resolved_names = ExportWalk::default().resolve(source, file);
    let mut groups: IndexMap<String, Vec<String>> = IndexMap::new();
    for (name, origin) in Rc::unwrap_or_clone(resolved_names) {
        groups.entry(origin).or_default().push(name);
    }
    groups
        .into_iter()
        .map(|(origin, names)| ExportGroup { origin, names })
        .collect()
}

#[derive(Default)]
struct ExportWalk {
    visiting: HashSet<String>,
    seen: HashSet<String>,
    shared: HashMap<String, Rc<IndexMap<String, String>>>,
    cycle_cuts: usize,
}

impl ExportWalk {
    /// Only a repeated dependency earns a cache entry. A walk cut by an active ancestor is path-dependent and cannot be reused.
    fn resolve(&mut self, source: &SourceContext, file: &str) -> Rc<IndexMap<String, String>> {
        if self.visiting.contains(file) {
            self.cycle_cuts += 1;
            return Rc::default();
        }
        if let Some(done) = self.shared.get(file) {
            return Rc::clone(done);
        }
        let Some(metrics) = source.file_metrics(file) else {
            return Rc::default();
        };
        let cuts = self.cycle_cuts;
        let repeated = !self.seen.insert(file.to_string());
        self.visiting.insert(file.to_string());
        let mut resolved_names: IndexMap<String, String> = IndexMap::new();
        let named_reexports: IndexSet<&str> = metrics
            .typescript_reexports
            .iter()
            .flat_map(|reexport| reexport.bindings.iter().flatten())
            .map(|binding| binding.exported.as_str())
            .collect();
        for name in &metrics.exported_names {
            if !named_reexports.contains(name.as_str()) {
                resolved_names.insert(name.clone(), file.to_string());
            }
        }
        if file.ends_with("__init__.py") {
            for (name, origin) in python_surface_exports(source, file) {
                resolved_names.insert(name, origin);
            }
        }
        for reexport in &metrics.typescript_reexports {
            let target = source
                .resolver
                .typescript_reexport_source(&join(&[&source.root, file]), &reexport.target);
            let Some(target) = target else {
                for binding in reexport.bindings.iter().flatten() {
                    resolved_names.insert(binding.exported.clone(), reexport.target.clone());
                }
                continue;
            };
            let Some(bindings) = &reexport.bindings else {
                for (name, origin) in Rc::unwrap_or_clone(self.resolve(source, &target)) {
                    resolved_names.entry(name).or_insert(origin);
                }
                continue;
            };
            let nested = LazyCell::new(|| self.resolve(source, &target));
            for binding in bindings {
                let origin = match &binding.imported {
                    None => target.clone(),
                    Some(imported) => nested.get(imported).unwrap_or(&target).clone(),
                };
                resolved_names.insert(binding.exported.clone(), origin);
            }
        }
        self.visiting.remove(file);
        let result = Rc::new(resolved_names);
        if repeated && self.cycle_cuts == cuts {
            self.shared.insert(file.to_owned(), Rc::clone(&result));
        }
        result
    }
}

// A possibly indented `from .x import names` line, capturing the module and the rest of the line: `    from .models import User, Group as G` → `.models`, `User, Group as G`. The indentation class is whitespace that ends no line: plain `\s*` would run on through every following blank line from each line start, which is quadratic in a file of them.
static PYTHON_RELATIVE_IMPORT: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^[^\S\n\r\u2028\u2029]*from\s+(\.[\w.]*)\s+import\s+([^\n]+)",
        "gm",
    )
});
static PYTHON_DEFINITION: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(?:async\s+def|def|class)\s+([A-Za-z_]\w*)", "gm"));
static AS_KEYWORD: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+as\s+", ""));
static LEADING_DOTS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\.+", ""));

/// Resolves explicit Python package imports and local definitions to their owning modules by line regex, so only single-line relative `from .x import a, b` statements count and parenthesized imports are skipped; an alias names the binding, private names are left out, and an unreadable file yields no names.
fn python_surface_exports(source: &SourceContext, file: &str) -> IndexMap<String, String> {
    let file_path = join(&[&source.root, file]);
    let mut resolved_names: IndexMap<String, String> = IndexMap::new();
    let Ok(text) = read_text_lossy(Path::new(&file_path)) else {
        return resolved_names;
    };
    for found in PYTHON_RELATIVE_IMPORT.match_all(&text) {
        let names = found.group(2).unwrap_or("");
        let origin = python_surface_import_origin(file, found.group(1).unwrap_or(""), source);
        let Some(origin) = origin else {
            continue;
        };
        if js_trim(names).starts_with('(') {
            continue;
        }
        for item in names.split(',') {
            let binding_parts = AS_KEYWORD.split(js_trim(item), None);
            let name = js_trim(
                binding_parts
                    .get(1)
                    .or(binding_parts.first())
                    .unwrap_or(&""),
            );
            if !name.is_empty() && name != "*" && !name.starts_with('_') {
                resolved_names.insert(name.to_string(), origin.clone());
            }
        }
    }
    for found in PYTHON_DEFINITION.match_all(&text) {
        let name = found.group(1).unwrap_or("");
        if !name.is_empty() && !name.starts_with('_') {
            resolved_names.insert(name.to_string(), file.to_string());
        }
    }
    resolved_names
}

/// Resolves one relative Python import module to a scanned source file, climbing `level - 1` directories above `file`'s own but never past the root: from `pkg/sub/__init__.py`, `..core` → `pkg/core.py` or else `pkg/core/__init__.py`, and `.models` → `pkg/sub/models.py` or its package; `None` for an absolute import or when neither file exists.
fn python_surface_import_origin(
    file: &str,
    raw_module: &str,
    source: &SourceContext,
) -> Option<String> {
    let level = LEADING_DOTS
        .exec(raw_module)
        .map_or(0, |dots| dots.as_str().len());
    if level == 0 {
        return None;
    }
    let directory = dirname(file);
    let package_parts: Vec<&str> = directory
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let module_parts = raw_module[level..]
        .split('.')
        .filter(|part| !part.is_empty());
    let base_length = (package_parts.len() + 1)
        .saturating_sub(level)
        .min(package_parts.len());
    let module_path = package_parts[..base_length]
        .iter()
        .copied()
        .chain(module_parts)
        .collect::<Vec<_>>()
        .join("/");
    [
        format!("{module_path}.py"),
        format!("{module_path}/__init__.py"),
    ]
    .into_iter()
    .find(|item| source.files_by_path.contains_key(item))
}
