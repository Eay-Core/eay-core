//! Import dependency graph views built from the Cortex Map v2 (`folder` and `file` levels).

use super::{load_map, refresh_map, CortexMap};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;

/// Maximum number of file nodes returned by the file-level graph endpoint.
pub const MAX_FILE_GRAPH_NODES: usize = 300;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GraphNode {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub symbol_count: usize,
    pub in_degree: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub weight: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CortexGraph {
    pub level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    pub truncated: bool,
    pub total_nodes: usize,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

/// Returns all repository files (sorted) that directly import `target`.
pub fn imported_by(map: &CortexMap, target: &str) -> Vec<String> {
    let mut importers = Vec::new();
    for (path, entry) in &map.files {
        if entry.imports.iter().any(|imp| imp == target) {
            importers.push(path.clone());
        }
    }
    importers
}

fn folder_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => ".".to_string(),
    }
}

/// Builds a `folder` or `file` dependency graph for `root` from the Cortex Map.
pub fn build_graph(root: &Path, level: &str, focus: Option<&str>) -> Result<CortexGraph, String> {
    let level = if level.trim().is_empty() { "folder" } else { level.trim() };
    if level != "folder" && level != "file" {
        return Err(format!("Invalid graph level '{level}'; expected 'folder' or 'file'"));
    }
    let map = match load_map(root) {
        Some(m) => m,
        None => refresh_map(root)?.0,
    };
    let clean_focus = focus.map(|f| f.trim().trim_start_matches("./").trim_end_matches('/')).filter(|f| !f.is_empty());

    Ok(match level {
        "folder" => build_folder_graph(&map, clean_focus),
        _ => build_file_graph(&map, clean_focus),
    })
}

fn build_folder_graph(map: &CortexMap, focus: Option<&str>) -> CortexGraph {
    let mut folder_symbols: BTreeMap<String, usize> = BTreeMap::new();
    let mut folder_files: BTreeMap<String, usize> = BTreeMap::new();
    let mut folder_langs: BTreeMap<String, HashMap<String, usize>> = BTreeMap::new();
    let mut edge_weights: BTreeMap<(String, String), usize> = BTreeMap::new();

    for (path, entry) in &map.files {
        let dir = folder_of(path);
        *folder_symbols.entry(dir.clone()).or_insert(0) += entry.symbols.len();
        *folder_files.entry(dir.clone()).or_insert(0) += 1;
        if let Some(lang) = &entry.lang {
            *folder_langs.entry(dir.clone()).or_default().entry(lang.clone()).or_insert(0) += 1;
        }
        for imp in &entry.imports {
            if !map.files.contains_key(imp) {
                continue;
            }
            let target_dir = folder_of(imp);
            if target_dir != dir {
                *edge_weights.entry((dir.clone(), target_dir)).or_insert(0) += 1;
            }
        }
    }

    let total_nodes = folder_files.len();

    // Optional focus narrows folder view to matching subtree + direct neighbors.
    let allowed: Option<BTreeSet<String>> = focus.map(|f| {
        let mut set = BTreeSet::new();
        for dir in folder_files.keys() {
            if dir == f || dir.starts_with(&format!("{f}/")) {
                set.insert(dir.clone());
            }
        }
        let seeds: Vec<String> = set.iter().cloned().collect();
        for (from, to) in edge_weights.keys() {
            if seeds.iter().any(|s| s == from || s == to) {
                set.insert(from.clone());
                set.insert(to.clone());
            }
        }
        set
    });

    let edges: Vec<GraphEdge> = edge_weights
        .into_iter()
        .filter(|((from, to), _)| allowed.as_ref().is_none_or(|a| a.contains(from) && a.contains(to)))
        .map(|((from, to), weight)| GraphEdge { from, to, weight })
        .collect();

    let mut in_deg: HashMap<String, usize> = HashMap::new();
    for e in &edges {
        *in_deg.entry(e.to.clone()).or_insert(0) += e.weight;
    }

    let nodes: Vec<GraphNode> = folder_files
        .into_iter()
        .filter(|(dir, _)| allowed.as_ref().is_none_or(|a| a.contains(dir)))
        .map(|(dir, file_count)| {
            let dominant_lang = folder_langs
                .get(&dir)
                .and_then(|counts| counts.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0))).map(|(l, _)| l.clone()));
            GraphNode {
                symbol_count: folder_symbols.get(&dir).copied().unwrap_or(0),
                in_degree: in_deg.get(&dir).copied().unwrap_or(0),
                lang: dominant_lang,
                file_count: Some(file_count),
                path: dir,
            }
        })
        .collect();

    CortexGraph {
        level: "folder".to_string(),
        focus: focus.map(String::from),
        truncated: nodes.len() < total_nodes,
        total_nodes,
        nodes,
        edges,
    }
}

fn build_file_graph(map: &CortexMap, focus: Option<&str>) -> CortexGraph {
    let total_nodes = map.files.len();

    let mut in_deg: HashMap<&str, usize> = HashMap::new();
    let mut rev_adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (from, entry) in &map.files {
        for to in &entry.imports {
            if map.files.contains_key(to) {
                *in_deg.entry(to.as_str()).or_insert(0) += 1;
                rev_adj.entry(to.as_str()).or_default().push(from.as_str());
            }
        }
    }

    let selected: BTreeSet<String> = if let Some(f) = focus {
        let mut chosen = BTreeSet::new();
        let mut queue = VecDeque::new();

        if map.files.contains_key(f) {
            chosen.insert(f.to_string());
            queue.push_back(f);
        } else {
            let prefix = format!("{f}/");
            let mut matching: Vec<&str> = map.files.keys().filter(|p| p.starts_with(&prefix)).map(String::as_str).collect();
            matching.sort_by(|a, b| {
                let da = in_deg.get(a).copied().unwrap_or(0);
                let db = in_deg.get(b).copied().unwrap_or(0);
                db.cmp(&da).then_with(|| a.cmp(b))
            });
            for p in matching.into_iter().take(MAX_FILE_GRAPH_NODES) {
                chosen.insert(p.to_string());
                queue.push_back(p);
            }
        }

        // BFS outward along both imports and imported_by up to MAX_FILE_GRAPH_NODES.
        while let Some(curr) = queue.pop_front() {
            if chosen.len() >= MAX_FILE_GRAPH_NODES {
                break;
            }
            let mut neighbors: Vec<&str> = Vec::new();
            if let Some(entry) = map.files.get(curr) {
                for imp in &entry.imports {
                    if map.files.contains_key(imp) {
                        neighbors.push(imp.as_str());
                    }
                }
            }
            if let Some(importers) = rev_adj.get(curr) {
                neighbors.extend(importers.iter().copied());
            }
            neighbors.sort_by(|a, b| {
                let da = in_deg.get(a).copied().unwrap_or(0);
                let db = in_deg.get(b).copied().unwrap_or(0);
                db.cmp(&da).then_with(|| a.cmp(b))
            });
            neighbors.dedup();
            for next in neighbors {
                if chosen.len() >= MAX_FILE_GRAPH_NODES {
                    break;
                }
                if chosen.insert(next.to_string()) {
                    queue.push_back(next);
                }
            }
        }
        chosen
    } else if total_nodes <= MAX_FILE_GRAPH_NODES {
        map.files.keys().cloned().collect()
    } else {
        let mut ranked: Vec<&str> = map.files.keys().map(String::as_str).collect();
        ranked.sort_by(|a, b| {
            let deg_a = in_deg.get(a).copied().unwrap_or(0) + map.files.get(*a).map(|e| e.imports.len()).unwrap_or(0);
            let deg_b = in_deg.get(b).copied().unwrap_or(0) + map.files.get(*b).map(|e| e.imports.len()).unwrap_or(0);
            let sym_a = map.files.get(*a).map(|e| e.symbols.len()).unwrap_or(0);
            let sym_b = map.files.get(*b).map(|e| e.symbols.len()).unwrap_or(0);
            deg_b.cmp(&deg_a).then_with(|| sym_b.cmp(&sym_a)).then_with(|| a.cmp(b))
        });
        ranked.into_iter().take(MAX_FILE_GRAPH_NODES).map(String::from).collect()
    };

    let mut edges = Vec::new();
    for from in &selected {
        if let Some(entry) = map.files.get(from) {
            for to in &entry.imports {
                if selected.contains(to) {
                    edges.push(GraphEdge { from: from.clone(), to: to.clone(), weight: 1 });
                }
            }
        }
    }

    let nodes: Vec<GraphNode> = selected
        .iter()
        .filter_map(|path| {
            let entry = map.files.get(path)?;
            Some(GraphNode {
                path: path.clone(),
                lang: entry.lang.clone(),
                symbol_count: entry.symbols.len(),
                in_degree: in_deg.get(path.as_str()).copied().unwrap_or(0),
                file_count: None,
            })
        })
        .collect();

    CortexGraph {
        level: "file".to_string(),
        focus: focus.map(String::from),
        truncated: nodes.len() < total_nodes,
        total_nodes,
        nodes,
        edges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn folder_graph_aggregates_edges_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/api")).unwrap();
        fs::create_dir_all(dir.path().join("src/core")).unwrap();
        fs::write(dir.path().join("src/core/db.ts"), "export function query() {}\n").unwrap();
        fs::write(dir.path().join("src/core/auth.ts"), "export function verify() {}\n").unwrap();
        fs::write(
            dir.path().join("src/api/users.ts"),
            "import { query } from '../core/db';\nimport { verify } from '../core/auth';\nexport function listUsers() {}\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/api/orders.ts"), "import { query } from '../core/db';\nexport function listOrders() {}\n").unwrap();

        let g = build_graph(dir.path(), "folder", None).unwrap();
        assert_eq!(g.level, "folder");
        assert_eq!(g.nodes.len(), 2);
        let core_node = g.nodes.iter().find(|n| n.path == "src/core").unwrap();
        assert_eq!(core_node.in_degree, 3);
        assert_eq!(core_node.file_count, Some(2));
        assert_eq!(core_node.lang.as_deref(), Some("typescript"));
        assert_eq!(g.edges, vec![GraphEdge { from: "src/api".into(), to: "src/core".into(), weight: 3 }]);
    }

    #[test]
    fn file_graph_caps_at_300_nodes_and_centers_around_focus() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/hub.ts"), "export const HUB = 1;\n").unwrap();
        for i in 0..340 {
            let content = if i < 10 {
                format!("import {{ HUB }} from './hub';\nexport const v{i} = HUB;\n")
            } else {
                format!("export const v{i} = {i};\n")
            };
            fs::write(dir.path().join(format!("src/f{i:03}.ts")), content).unwrap();
        }
        refresh_map(dir.path()).unwrap();

        let unfiltered = build_graph(dir.path(), "file", None).unwrap();
        assert_eq!(unfiltered.total_nodes, 341);
        assert_eq!(unfiltered.nodes.len(), MAX_FILE_GRAPH_NODES);
        assert!(unfiltered.truncated);

        let focused = build_graph(dir.path(), "file", Some("src/hub.ts")).unwrap();
        assert!(focused.nodes.len() <= MAX_FILE_GRAPH_NODES);
        assert!(focused.nodes.iter().any(|n| n.path == "src/hub.ts" && n.in_degree == 10));
        assert_eq!(focused.edges.len(), 10);
    }
}
