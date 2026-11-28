//! One operation's import resolution for both language families, limited to targets inside the inspected file inventory.

use indexmap::IndexSet;

use super::super::scanner::{FileImports, SourceLanguage, TypeScriptImportKind};
use super::python_imports::{PythonModuleIndex, python_import_targets, python_module_index};
use super::typescript_imports::{TypeScriptResolver, typescript_import_targets};

/// Holds the Python module index and TypeScript resolution caches, so build one per operation rather than per file.
pub struct ImportResolver {
    file_paths: IndexSet<String>,
    python_modules: PythonModuleIndex,
    typescript: TypeScriptResolver,
}

impl ImportResolver {
    /// Fails when `root` cannot be resolved to a real path.
    pub fn new(root: &str, file_paths: IndexSet<String>) -> anyhow::Result<Self> {
        Ok(Self {
            python_modules: python_module_index(&file_paths),
            typescript: TypeScriptResolver::new(root, file_paths.clone())?,
            file_paths,
        })
    }

    /// Sorted project-relative paths of the inventoried files that `metrics`' file imports or re-exports.
    pub fn targets(&self, metrics: &FileImports) -> Vec<String> {
        if metrics.is_language(SourceLanguage::Python) {
            python_import_targets(metrics, &self.file_paths, &self.python_modules)
        } else {
            typescript_import_targets(metrics, &self.typescript)
        }
    }

    /// Only a plain module in the inventory supplies source declarations for a re-export.
    pub fn typescript_reexport_source(&self, file_path: &str, specifier: &str) -> Option<String> {
        self.typescript
            .resolve(file_path, specifier, TypeScriptImportKind::Import)
            .filter(|target| target.plain_module)
            .map(|target| target.path)
    }
}
