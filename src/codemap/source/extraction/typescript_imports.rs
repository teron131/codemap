//! Resolves TypeScript-family imports with Oxc in each importing file's own configuration. Only targets inside the inspected file inventory are kept.

use std::fs;
use std::io::ErrorKind;

use indexmap::IndexSet;
use oxc_resolver::{ResolveOptions, Resolver, TsconfigDiscovery};

use crate::path_utils::{dirname, relative, resolve};
use crate::text_utils::compare_text;

use super::super::scanner::{FileImports, SourceLanguage, TypeScriptImportKind};

/// Owns one operation's resolution caches and keeps runtime package targets outside the inspected source inventory.
pub struct TypeScriptResolver {
    root: String,
    file_paths: IndexSet<String>,
    imports: Resolver,
    requires: Resolver,
}

impl TypeScriptResolver {
    /// Fails when `root` cannot be resolved to a real path.
    pub fn new(root: &str, file_paths: IndexSet<String>) -> anyhow::Result<Self> {
        let root = match fs::canonicalize(root) {
            Ok(real) => real.to_string_lossy().into_owned(),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                anyhow::bail!("ENOENT: no such file or directory, realpath '{root}'")
            }
            Err(error) => return Err(error.into()),
        };
        let extensions: Vec<String> = SourceLanguage::TypeScript
            .suffixes()
            .iter()
            .map(|suffix| (*suffix).to_string())
            .collect();
        let options = ResolveOptions {
            tsconfig: Some(TsconfigDiscovery::Auto),
            extensions: extensions.clone(),
            // NodeNext-style `./x.js` specifiers name their `.ts` sources.
            extension_alias: [".js", ".jsx", ".mjs", ".cjs"]
                .iter()
                .map(|extension| {
                    let mut targets = vec![(*extension).to_string()];
                    targets.extend(
                        extensions
                            .iter()
                            .filter(|suffix| suffix.as_str() != *extension)
                            .cloned(),
                    );
                    ((*extension).to_string(), targets)
                })
                .collect(),
            // `source` leads conditions and main fields so workspace packages resolve to authored files in the inventory rather than build output.
            condition_names: strings(&["source", "import", "node", "default"]),
            main_fields: strings(&["source", "module", "main"]),
            builtin_modules: true,
            node_path: false,
            ..ResolveOptions::default()
        };
        let imports = Resolver::new(options.clone());
        let requires = imports.clone_with_options(ResolveOptions {
            condition_names: strings(&["source", "require", "node", "default"]),
            ..options
        });
        Ok(Self {
            root,
            file_paths,
            imports,
            requires,
        })
    }

    /// Resolves from the importing file's own tsconfig, retrying a relative specifier from the file's directory when that fails; `None` unless the target is an inventoried file.
    pub fn resolve(
        &self,
        file_path: &str,
        specifier: &str,
        kind: TypeScriptImportKind,
    ) -> Option<ResolvedImport> {
        let resolver = match kind {
            TypeScriptImportKind::Require => &self.requires,
            TypeScriptImportKind::Import => &self.imports,
        };
        let absolute_path = resolve(&[file_path]);
        let mut resolved = resolver.resolve_file(&absolute_path, specifier).ok();
        if resolved.is_none() && specifier.starts_with('.') {
            resolved = resolver.resolve(dirname(&absolute_path), specifier).ok();
        }
        let resolution = resolved?;
        let relative_path = relative(&self.root, &resolution.path().to_string_lossy());
        self.file_paths
            .contains(&relative_path)
            .then(|| ResolvedImport {
                path: relative_path,
                plain_module: resolution.query().is_none() && resolution.fragment().is_none(),
            })
    }
}

/// Resource queries and fragments still create file dependencies, but a loader may change which names that file exports.
pub struct ResolvedImport {
    pub path: String,
    pub plain_module: bool,
}

/// Sorted inventoried targets of the file's imports and re-exports: a `require` resolves with `require` conditions, and every import and re-export with `import` ones.
pub fn typescript_import_targets(
    metrics: &FileImports,
    resolver: &TypeScriptResolver,
) -> Vec<String> {
    let imports = metrics
        .typescript_imports
        .iter()
        .map(|import| (&import.target, import.kind));
    let reexports = metrics
        .typescript_reexports
        .iter()
        .map(|reexport| (&reexport.target, TypeScriptImportKind::Import));
    let mut targets: Vec<String> = imports
        .chain(reexports)
        .filter_map(|(specifier, kind)| resolver.resolve(&metrics.path, specifier, kind))
        .map(|target| target.path)
        .collect();
    targets.sort_by(|left, right| compare_text(left, right));
    targets.dedup();
    targets
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}
