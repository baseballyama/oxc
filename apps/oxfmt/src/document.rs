//! Formats one document that is not read from disk, as `oxfmt --stdin-filepath` formats it, for a
//! host such as a language server.

use std::path::Path;

use ignore::gitignore::Gitignore;

use oxc_allocator::{Allocator, AllocatorPool};
use oxc_diagnostics::OxcDiagnostic;
use oxc_formatter::{Source, SourceType};
use serde_json::Value;

use crate::core::{
    ConfigResolver, ConfigScopes, FormatResult, ResolveOutcome, SourceFormatter,
    build_global_ignore_matchers, host::HostFormatters, is_ignored, resolve_ignore_paths, utils,
};

/// The configuration of every document below one directory, loaded once.
pub struct DocumentFormatter {
    scopes: ConfigScopes,
    /// `.prettierignore` below the directory.
    ignore: Vec<Gitignore>,
    formatter: SourceFormatter,
    allocator_pool: AllocatorPool,
}

impl DocumentFormatter {
    /// Loads the configuration oxfmt would load when run in `cwd`, with nested configurations.
    ///
    /// # Errors
    /// The message oxfmt prints when the configuration or `.prettierignore` does not load.
    pub fn new(cwd: &Path, hosts: HostFormatters) -> Result<Self, String> {
        let scopes = ConfigScopes::load(
            cwd,
            None,
            true,
            hosts,
            #[cfg(feature = "napi")]
            None,
        )?;
        let ignore = resolve_ignore_paths(cwd, &[])
            .and_then(|paths| build_global_ignore_matchers(cwd, &[], &paths))?;
        // One allocator: a host formats on its own threads, and the pool makes more when they share it.
        let allocator_pool = AllocatorPool::new(1);
        Ok(Self { scopes, ignore, formatter: SourceFormatter::new(), allocator_pool })
    }

    /// The text of the document at `path` formatted, or `None` when oxfmt would leave it as it is:
    /// an ignored path, a file type it does not format, or one a missing plugin formats.
    /// `.gitignore` does not count, as for `--stdin-filepath`: the document was asked for.
    ///
    /// # Errors
    /// The configuration of the file's directory does not load, or the text does not parse.
    pub fn format(&self, path: &Path, text: &str) -> Result<Option<String>, String> {
        if is_ignored(&self.ignore, path, false, true) {
            return Ok(None);
        }
        let resolver = self.scopes.resolve(path)?;
        if resolver.is_path_ignored(path, false) {
            return Ok(None);
        }
        let Some(strategy) = resolver.classify(path, None) else {
            return Ok(None);
        };
        let plan = match resolver.resolve(path, strategy)? {
            ResolveOutcome::Format(plan) => plan,
            ResolveOutcome::MissingPlugin(_) => return Ok(None),
        };
        let allocator = self.allocator_pool.get();
        let source = Source::from_str(text, SourceType::default(), &allocator);
        match self.formatter.format(source, plan) {
            FormatResult::Success { code, .. } => Ok(Some(code)),
            FormatResult::Error { diagnostics, .. } => {
                Err(diagnostics.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))
            }
        }
    }

    /// The names of the files whose change can change what [`Self::format`] does.
    pub fn configuration_files() -> Vec<&'static str> {
        let mut names = crate::core::config_discovery().config_file_names();
        names.extend([".editorconfig", ".prettierignore"]);
        names
    }
}

/// The text of the document at `path` formatted with `options`, oxfmt's configuration as JSON.
///
/// As the JavaScript `format()` does, it reads no configuration or ignore file, and a relative
/// path, in `options` or `path`, resolves against `cwd`.
///
/// # Errors
/// The options do not validate, oxfmt does not format the file type or the options disable it, or
/// the text does not parse.
pub fn format_with_options(
    path: &Path,
    text: &str,
    options: Value,
    cwd: &Path,
    hosts: HostFormatters,
) -> Result<String, Vec<OxcDiagnostic>> {
    let error = |message: String| vec![OxcDiagnostic::error(message)];
    // Messages name the file as the caller did.
    let name = path.display();
    let path = utils::normalize_relative_path(cwd, path);
    let resolver = ConfigResolver::from_options(options, cwd, hosts)
        .map_err(|err| error(format!("Failed to parse configuration: {err}")))?;
    let strategy = resolver
        .classify(&path, None)
        .ok_or_else(|| error(format!("Unsupported file type: {name}")))?;
    let plan = match resolver.resolve(&path, strategy).map_err(error)? {
        ResolveOutcome::Format(plan) => plan,
        ResolveOutcome::MissingPlugin(plugin) => {
            return Err(error(format!(
                "Cannot format `.{plugin}`: `{plugin}` plugin is not enabled in resolved config: {name}"
            )));
        }
    };
    let allocator = Allocator::default();
    let source = Source::from_str(text, SourceType::default(), &allocator);
    match SourceFormatter::new().format(source, plan) {
        FormatResult::Success { code, .. } => Ok(code),
        FormatResult::Error { diagnostics, .. } => Err(diagnostics),
    }
}
