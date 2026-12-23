use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, Package, PackageId};

use crate::error::{Error, Result};
use crate::graph::DependencyGraph;
use crate::manifest;

#[derive(Debug)]
pub struct Workspace {
    metadata: Metadata,
}

impl Workspace {
    pub fn discover(start: impl AsRef<Path>) -> Result<Self> {
        let start = start.as_ref();
        let start = if start.is_file() {
            start.parent().unwrap_or(start)
        } else {
            start
        };

        let mut command = MetadataCommand::new();
        command.current_dir(start);
        let metadata = command.exec()?;

        Ok(Self { metadata })
    }

    pub(crate) fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    pub fn root(&self) -> &Path {
        self.metadata.workspace_root.as_std_path()
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root().join("Cargo.toml")
    }

    pub fn target_dir(&self) -> &Path {
        self.metadata.target_directory.as_std_path()
    }

    pub fn name(&self) -> String {
        if let Some(root_package) = self.metadata.root_package() {
            return root_package.name.to_string();
        }

        self.root()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_string()
    }

    pub fn is_workspace(&self) -> bool {
        manifest::has_workspace_table(self.manifest_path()).unwrap_or(false)
    }

    pub fn packages(&self) -> Vec<&Package> {
        let mut packages = self.metadata.workspace_packages();
        packages.sort_by(|left, right| left.name.cmp(&right.name));
        packages
    }

    pub fn package(&self, name: &str) -> Option<&Package> {
        self.packages()
            .into_iter()
            .find(|package| package.name.as_ref() == name)
    }

    pub fn package_kind(&self, name: &str) -> Option<&'static str> {
        let package = self.package(name)?;
        let has_bin = package.targets.iter().any(|target| target.is_bin());

        if !has_bin {
            return Some("library");
        }

        let uses_web = package
            .dependencies
            .iter()
            .any(|dependency| matches!(dependency.name.as_str(), "rustnx" | "rustnx-web"));

        Some(if uses_web { "webapi" } else { "console" })
    }

    pub fn package_for_dir(&self, dir: impl AsRef<Path>) -> Option<&Package> {
        let dir = dir.as_ref();
        let mut best: Option<&Package> = None;
        let mut best_len = 0;

        for package in self.packages() {
            let package_dir = package.manifest_path.parent()?;
            let package_dir = package_dir.as_std_path();

            if dir.starts_with(package_dir) {
                let len = package_dir.components().count();
                if len >= best_len {
                    best = Some(package);
                    best_len = len;
                }
            }
        }

        best
    }

    pub fn graph(&self) -> Result<DependencyGraph> {
        let members: HashSet<PackageId> = self.metadata.workspace_members.iter().cloned().collect();

        let names: HashMap<PackageId, String> = self
            .metadata
            .packages
            .iter()
            .filter(|package| members.contains(&package.id))
            .map(|package| (package.id.clone(), package.name.to_string()))
            .collect();

        let paths: HashMap<PackageId, PathBuf> = self
            .metadata
            .packages
            .iter()
            .filter(|package| members.contains(&package.id))
            .filter_map(|package| {
                let dir = package.manifest_path.parent()?.as_std_path().to_path_buf();
                Some((package.id.clone(), dir))
            })
            .collect();

        let resolve = self
            .metadata
            .resolve
            .as_ref()
            .ok_or(Error::MissingResolve)?;

        let mut edges = HashSet::new();
        for node in &resolve.nodes {
            if !members.contains(&node.id) {
                continue;
            }

            for dependency in &node.deps {
                let is_dev_only = !dependency.dep_kinds.is_empty()
                    && dependency
                        .dep_kinds
                        .iter()
                        .all(|kind| kind.kind == DependencyKind::Development);

                if members.contains(&dependency.pkg) && !is_dev_only {
                    edges.insert((node.id.clone(), dependency.pkg.clone()));
                }
            }
        }

        let mut nodes: Vec<PackageId> = self.metadata.workspace_members.clone();
        nodes.sort_by(|left, right| names.get(left).cmp(&names.get(right)));

        let mut edges: Vec<(PackageId, PackageId)> = edges.into_iter().collect();
        edges.sort_by(|(left_from, left_to), (right_from, right_to)| {
            names
                .get(left_from)
                .cmp(&names.get(right_from))
                .then_with(|| names.get(left_to).cmp(&names.get(right_to)))
        });

        DependencyGraph::new(nodes, edges, names, paths)
    }

    pub fn add_reference(&self, from_package: &str, target_package: &str) -> Result<bool> {
        if from_package == target_package {
            return Err(Error::InvalidReference(format!(
                "package {from_package:?} cannot reference itself"
            )));
        }

        let from = self
            .package(from_package)
            .ok_or_else(|| Error::PackageNotFound(from_package.to_string()))?;
        let target = self
            .package(target_package)
            .ok_or_else(|| Error::PackageNotFound(target_package.to_string()))?;

        let graph = self.graph()?;
        if reaches(&graph, target_package, from_package) {
            return Err(Error::DependencyCycle(format!(
                "{from_package} -> {target_package}"
            )));
        }

        let target_dir = target
            .manifest_path
            .parent()
            .map(|p| p.as_std_path())
            .ok_or_else(|| {
                Error::MissingPackageManifest(target.manifest_path.as_std_path().to_path_buf())
            })?;

        manifest::add_path_dependency(
            from.manifest_path.as_std_path(),
            target.name.as_ref(),
            target_dir,
        )
    }

    pub fn remove_reference(&self, from_package: &str, target_package: &str) -> Result<bool> {
        let from = self
            .package(from_package)
            .ok_or_else(|| Error::PackageNotFound(from_package.to_string()))?;
        let target_name = self
            .package(target_package)
            .map(|p| p.name.as_ref())
            .unwrap_or(target_package);

        manifest::remove_path_dependency(from.manifest_path.as_std_path(), target_name)
    }
}

fn reaches(graph: &DependencyGraph, start: &str, goal: &str) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![start.to_string()];

    while let Some(current) = stack.pop() {
        if current == goal {
            return true;
        }
        if !visited.insert(current.clone()) {
            continue;
        }
        for dep in graph.dependencies(&current) {
            stack.push(dep);
        }
    }

    false
}
