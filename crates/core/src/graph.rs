use std::collections::HashMap;
use std::path::PathBuf;

use cargo_metadata::PackageId;
use petgraph::Direction;
use petgraph::algo::toposort;
use petgraph::graph::{DiGraph, NodeIndex};

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct DependencyGraph {
    graph: DiGraph<PackageId, ()>,
    names: HashMap<PackageId, String>,
    paths: HashMap<PackageId, PathBuf>,
    indexes: HashMap<PackageId, NodeIndex>,
}

impl DependencyGraph {
    pub(crate) fn new(
        nodes: Vec<PackageId>,
        edges: Vec<(PackageId, PackageId)>,
        names: HashMap<PackageId, String>,
        paths: HashMap<PackageId, PathBuf>,
    ) -> Result<Self> {
        let mut graph = DiGraph::new();
        let mut indexes = HashMap::new();

        for node in nodes {
            let index = graph.add_node(node.clone());
            indexes.insert(node, index);
        }

        for (from, to) in edges {
            let from_index = indexes[&from];
            let to_index = indexes[&to];
            graph.add_edge(from_index, to_index, ());
        }

        let graph = Self {
            graph,
            names,
            paths,
            indexes,
        };

        graph.build_order()?;
        Ok(graph)
    }

    pub fn package_count(&self) -> usize {
        self.graph.node_count()
    }

    pub fn package_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .graph
            .node_indices()
            .filter_map(|index| self.name_of(index))
            .collect();
        names.sort();
        names
    }

    pub fn edges(&self) -> Vec<(String, String)> {
        let mut edges: Vec<(String, String)> = self
            .graph
            .edge_indices()
            .filter_map(|edge| {
                let (from, to) = self.graph.edge_endpoints(edge)?;
                Some((self.name_of(from)?, self.name_of(to)?))
            })
            .collect();
        edges.sort();
        edges
    }

    pub fn build_order(&self) -> Result<Vec<String>> {
        let order = toposort(&self.graph, None).map_err(|cycle| {
            let name = self
                .name_of(cycle.node_id())
                .unwrap_or_else(|| "unknown package".to_string());
            Error::DependencyCycle(name)
        })?;

        Ok(order
            .into_iter()
            .rev()
            .filter_map(|index| self.name_of(index))
            .collect())
    }

    pub fn dependencies(&self, name: &str) -> Vec<String> {
        let Some(index) = self.index_of(name) else {
            return Vec::new();
        };

        let mut dependencies: Vec<String> = self
            .graph
            .neighbors_directed(index, Direction::Outgoing)
            .filter_map(|index| self.name_of(index))
            .collect();
        dependencies.sort();
        dependencies
    }

    pub fn dependents(&self, name: &str) -> Vec<String> {
        let Some(index) = self.index_of(name) else {
            return Vec::new();
        };

        let mut dependents: Vec<String> = self
            .graph
            .neighbors_directed(index, Direction::Incoming)
            .filter_map(|index| self.name_of(index))
            .collect();
        dependents.sort();
        dependents
    }

    pub fn path(&self, name: &str) -> Option<&PathBuf> {
        self.index_of(name)
            .and_then(|index| self.graph.node_weight(index))
            .and_then(|id| self.paths.get(id))
    }

    fn index_of(&self, name: &str) -> Option<NodeIndex> {
        self.indexes.iter().find_map(|(id, index)| {
            let candidate = self.names.get(id)?;
            (candidate == name).then_some(*index)
        })
    }

    fn name_of(&self, index: NodeIndex) -> Option<String> {
        self.graph
            .node_weight(index)
            .and_then(|id| self.names.get(id))
            .cloned()
    }
}
