//! Crate boundary rules from `rustnx.toml` (`[boundaries]`): which workspace packages a
//! package may depend on, and which external crates it must not use.
//!
//! ```toml
//! [boundaries]
//! "crates/domain" = ["crates/shared"]      # list form: allowed workspace dependencies
//!
//! [boundaries."apps/*"]                    # table form
//! allow = ["crates/*"]
//! deny-external = ["sqlx", "rustnx-web"]
//!
//! [boundaries.options]
//! check-dev = true                         # also check dev-dependencies
//! ```

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, PackageId};
use glob::{MatchOptions, Pattern};
use serde::Serialize;

use crate::workspace::Workspace;

const MATCH: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// Errors from boundary checks.
#[non_exhaustive]
pub enum BoundaryError {
    /// `rustnx.toml` is missing, malformed, or has an invalid `[boundaries]` table.
    Config(String),
    /// The workspace could not be read.
    Workspace(crate::Error),
    /// Dependencies break the rules (only from [`check_workspace`]).
    Violations(Vec<BoundaryViolation>),
}

impl fmt::Display for BoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "invalid boundary rules: {message}"),
            Self::Workspace(error) => write!(f, "{error}"),
            Self::Violations(violations) => {
                write!(f, "{} boundary violation(s):", violations.len())?;
                for violation in violations {
                    write!(f, "\n  {violation}")?;
                }
                Ok(())
            }
        }
    }
}

// `unwrap()` in a test prints `Debug`; show the readable list there too.
impl fmt::Debug for BoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for BoundaryError {}

impl From<crate::Error> for BoundaryError {
    fn from(error: crate::Error) -> Self {
        Self::Workspace(error)
    }
}

/// A dependency that breaks a boundary rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BoundaryViolation {
    /// The depending workspace package.
    pub package: String,
    /// The dependency it must not have.
    pub dependency: String,
    /// `normal`, `build`, or `dev`.
    pub kind: &'static str,
    /// Whether `dependency` is an external (non-workspace) crate.
    pub external: bool,
    /// The `rustnx.toml` key of the rule.
    pub rule: String,
}

impl fmt::Display for BoundaryViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            "normal" => String::new(),
            other => format!(" ({other}-dependency)"),
        };
        if self.external {
            write!(
                f,
                "{} -> {}{kind}: external crate denied by \"{}\"",
                self.package, self.dependency, self.rule
            )
        } else {
            write!(
                f,
                "{} -> {}{kind}: not allowed by \"{}\"",
                self.package, self.dependency, self.rule
            )
        }
    }
}

#[derive(Debug)]
struct Rule {
    key: String,
    pattern: Pattern,
    allow: Vec<Pattern>,
    deny_external: Vec<Pattern>,
}

#[derive(Debug, Default)]
struct Rules {
    rules: Vec<Rule>,
    check_dev: bool,
}

/// Checks the workspace containing `path` against its `rustnx.toml` boundary rules, for
/// architecture tests:
///
/// ```no_run
/// #[test]
/// fn architecture() {
///     rustnx_core::boundaries::check_workspace(env!("CARGO_MANIFEST_DIR")).unwrap();
/// }
/// ```
///
/// Fails when there are violations, and also when `rustnx.toml` has no `[boundaries]`
/// rules, so a missing file cannot make the test pass silently.
pub fn check_workspace(path: impl AsRef<Path>) -> Result<(), BoundaryError> {
    let workspace = Workspace::discover(path)?;
    if read_rules(workspace.root())?.is_none() {
        return Err(BoundaryError::Config(format!(
            "no [boundaries] rules in {}",
            workspace.root().join("rustnx.toml").display()
        )));
    }
    let violations = workspace.check_boundaries()?;
    if violations.is_empty() {
        Ok(())
    } else {
        Err(BoundaryError::Violations(violations))
    }
}

impl Workspace {
    /// Dependencies that break the `[boundaries]` rules in `rustnx.toml`, sorted. Empty when
    /// every dependency is allowed or there are no rules.
    ///
    /// A package matched by one or more rule keys may depend only on workspace packages
    /// matched by those rules' `allow` globs, and not on external crates matched by their
    /// `deny-external` globs. Packages matched by no key are unrestricted. Dev-dependencies
    /// are checked only with `[boundaries.options] check-dev = true`.
    pub fn check_boundaries(&self) -> Result<Vec<BoundaryViolation>, BoundaryError> {
        let Some(rules) = read_rules(self.root())? else {
            return Ok(Vec::new());
        };
        let root = self
            .root()
            .canonicalize()
            .unwrap_or_else(|_| self.root().to_path_buf());
        let metadata = self.metadata();
        let members: Vec<&PackageId> = metadata.workspace_members.iter().collect();
        let dirs: HashMap<&PackageId, (String, PathBuf)> = metadata
            .packages
            .iter()
            .filter(|package| members.contains(&&package.id))
            .filter_map(|package| {
                let dir = package.manifest_path.parent()?.as_std_path();
                let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
                let relative = dir.strip_prefix(&root).ok()?.to_path_buf();
                Some((&package.id, (package.name.to_string(), relative)))
            })
            .collect();

        for rule in &rules.rules {
            if !dirs
                .values()
                .any(|(_, dir)| rule.pattern.matches_path_with(dir, MATCH))
            {
                return Err(BoundaryError::Config(format!(
                    "rule \"{}\" matches no workspace package",
                    rule.key
                )));
            }
            for allow in &rule.allow {
                if !dirs
                    .values()
                    .any(|(_, dir)| allow.matches_path_with(dir, MATCH))
                {
                    return Err(BoundaryError::Config(format!(
                        "\"{}\" in rule \"{}\" matches no workspace package",
                        allow.as_str(),
                        rule.key
                    )));
                }
            }
        }

        let names: HashMap<&PackageId, &str> = metadata
            .packages
            .iter()
            .map(|package| (&package.id, package.name.as_str()))
            .collect();
        let mut violations = BTreeSet::new();
        let Some(resolve) = &metadata.resolve else {
            return Err(BoundaryError::Workspace(crate::Error::MissingResolve));
        };
        for node in &resolve.nodes {
            let Some((package, dir)) = dirs.get(&node.id) else {
                continue;
            };
            let matching: Vec<&Rule> = rules
                .rules
                .iter()
                .filter(|rule| rule.pattern.matches_path_with(dir, MATCH))
                .collect();
            if matching.is_empty() {
                continue;
            }
            for dependency in &node.deps {
                let kinds: Vec<&'static str> = dependency
                    .dep_kinds
                    .iter()
                    .filter_map(|info| match info.kind {
                        DependencyKind::Normal => Some("normal"),
                        DependencyKind::Build => Some("build"),
                        DependencyKind::Development if rules.check_dev => Some("dev"),
                        _ => None,
                    })
                    .collect();
                let Some(kind) = kinds.first().copied() else {
                    continue;
                };
                if let Some((target, target_dir)) = dirs.get(&dependency.pkg) {
                    let allowed = matching.iter().any(|rule| {
                        rule.allow
                            .iter()
                            .any(|allow| allow.matches_path_with(target_dir, MATCH))
                    });
                    if !allowed {
                        violations.insert(Ordered(BoundaryViolation {
                            package: package.clone(),
                            dependency: target.clone(),
                            kind,
                            external: false,
                            rule: matching[0].key.clone(),
                        }));
                    }
                } else {
                    let name = names
                        .get(&dependency.pkg)
                        .copied()
                        .unwrap_or(dependency.name.as_str());
                    if let Some(rule) = matching.iter().find(|rule| {
                        rule.deny_external
                            .iter()
                            .any(|pattern| pattern.matches(name))
                    }) {
                        violations.insert(Ordered(BoundaryViolation {
                            package: package.clone(),
                            dependency: name.to_string(),
                            kind,
                            external: true,
                            rule: rule.key.clone(),
                        }));
                    }
                }
            }
        }
        Ok(violations
            .into_iter()
            .map(|violation| violation.0)
            .collect())
    }
}

/// Sorts violations by package, then dependency.
#[derive(PartialEq, Eq)]
struct Ordered(BoundaryViolation);

impl PartialOrd for Ordered {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Ordered {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.0.package, &self.0.dependency, self.0.kind).cmp(&(
            &other.0.package,
            &other.0.dependency,
            other.0.kind,
        ))
    }
}

fn read_rules(root: &Path) -> Result<Option<Rules>, BoundaryError> {
    let path = root.join("rustnx.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let config = |message: String| BoundaryError::Config(message);
    let document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error| config(format!("{}: {error}", path.display())))?;
    let Some(table) = document.get("boundaries") else {
        return Ok(None);
    };
    let table = table
        .as_table_like()
        .ok_or_else(|| config("`boundaries` must be a table".to_string()))?;

    let globs = |value: &toml_edit::Item, what: &str| -> Result<Vec<Pattern>, BoundaryError> {
        let array = value
            .as_array()
            .ok_or_else(|| config(format!("{what} must be an array of globs")))?;
        array
            .iter()
            .map(|item| {
                let text = item
                    .as_str()
                    .ok_or_else(|| config(format!("{what} must be an array of globs")))?;
                Pattern::new(text).map_err(|error| config(format!("{what}: {text:?}: {error}")))
            })
            .collect()
    };

    let mut rules = Rules::default();
    for (key, value) in table.iter() {
        if key == "options" {
            let options = value
                .as_table_like()
                .ok_or_else(|| config("`boundaries.options` must be a table".to_string()))?;
            for (option, value) in options.iter() {
                match option {
                    "check-dev" => {
                        rules.check_dev = value.as_bool().ok_or_else(|| {
                            config("`boundaries.options.check-dev` must be true or false".into())
                        })?;
                    }
                    other => {
                        return Err(config(format!(
                            "unknown option `boundaries.options.{other}` (expected `check-dev`)"
                        )));
                    }
                }
            }
            continue;
        }
        let pattern =
            Pattern::new(key).map_err(|error| config(format!("rule key {key:?}: {error}")))?;
        let what = format!("rule \"{key}\"");
        let (allow, deny_external) = if value.is_array() {
            (globs(value, &what)?, Vec::new())
        } else if let Some(rule) = value.as_table_like() {
            let mut allow = Vec::new();
            let mut deny = Vec::new();
            for (field, value) in rule.iter() {
                match field {
                    "allow" => allow = globs(value, &format!("{what} `allow`"))?,
                    "deny-external" => deny = globs(value, &format!("{what} `deny-external`"))?,
                    other => {
                        return Err(config(format!(
                            "unknown key `{other}` in {what} (expected `allow` or `deny-external`)"
                        )));
                    }
                }
            }
            (allow, deny)
        } else {
            return Err(config(format!(
                "{what} must be a list of allowed packages or a table with `allow` / `deny-external`"
            )));
        };
        rules.rules.push(Rule {
            key: key.to_string(),
            pattern,
            allow,
            deny_external,
        });
    }
    Ok(Some(rules))
}
