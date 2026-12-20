use crate::repo::Index;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DepsMode {
    None,
    Shallow,
    Full,
}

impl DepsMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "none" => DepsMode::None,
            "full" => DepsMode::Full,
            _ => DepsMode::Shallow, // default
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvePlan {
    pub packages: Vec<PlanPackage>,
}

#[derive(Debug, Clone)]
pub struct PlanPackage {
    pub name: String,
    pub version: String,
    pub filename: String,
    pub size: u64,
    pub repo: String,
    pub reason: String,
}

#[derive(Debug)]
pub enum ResolveError {
    NotFound(String),
    Cycle(Vec<String>),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ResolveError::NotFound(name) => write!(f, "package '{}' not found", name),
            ResolveError::Cycle(path) => write!(f, "dependency cycle: {}", path.join(" → ")),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn resolve(pkg_name: &str, index: &Index, mode: DepsMode) -> Result<ResolvePlan, ResolveError> {
    let mut plan = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut stack = std::collections::HashSet::new();
    let mut path = Vec::new();

    // 1. Сам пакет — всегда
    let pkg = index
        .find(pkg_name)
        .ok_or_else(|| ResolveError::NotFound(pkg_name.to_string()))?;

    plan.push(PlanPackage {
        name: pkg_name.to_string(),
        version: format!("{}-{}", pkg.version, pkg.release),
        filename: pkg.filename.clone(),
        size: pkg.size,
        repo: "citadel/core".to_string(),
        reason: "explicit".to_string(),
    });
    visited.insert(pkg_name.to_string());

    // 2. Зависимости
    if mode == DepsMode::None {
        return Ok(ResolvePlan { packages: plan });
    }

    let recurse = mode == DepsMode::Full;

    for dep in &pkg.depends {
        resolve_rec(
            dep,
            index,
            &mut plan,
            &mut visited,
            &mut stack,
            &mut path,
            recurse,
            0,
        )?;
    }

    Ok(ResolvePlan { packages: plan })
}

#[allow(clippy::too_many_arguments)]
fn resolve_rec(
    name: &str,
    index: &Index,
    plan: &mut Vec<PlanPackage>,
    visited: &mut std::collections::HashSet<String>,
    stack: &mut std::collections::HashSet<String>,
    path: &mut Vec<String>,
    recurse: bool,
    depth: usize,
) -> Result<(), ResolveError> {
    if depth > 64 {
        return Ok(());
    }

    let clean_name = name
        .split(['>', '<', '='])
        .next()
        .unwrap_or(name)
        .trim()
        .to_string();

    if visited.contains(&clean_name) {
        return Ok(());
    }
    if stack.contains(&clean_name) {
        path.push(clean_name.clone());
        return Err(ResolveError::Cycle(path.clone()));
    }

    // Ищем пакет
    let pkg = match index.find(&clean_name) {
        Some(p) => p,
        None => {
            let virtuals = index.find_by_provides(&clean_name);
            if virtuals.is_empty() {
                // Не падаем — просто пропускаем
                return Ok(());
            }
            virtuals[0].1
        }
    };

    stack.insert(clean_name.clone());
    path.push(clean_name.clone());

    // Рекурсия только если mode == Full
    if recurse {
        for dep in &pkg.depends {
            resolve_rec(dep, index, plan, visited, stack, path, true, depth + 1)?;
        }
    }

    path.pop();
    stack.remove(&clean_name);
    visited.insert(clean_name.clone());

    if !plan.iter().any(|p| p.name == clean_name) {
        plan.push(PlanPackage {
            name: clean_name,
            version: format!("{}-{}", pkg.version, pkg.release),
            filename: pkg.filename.clone(),
            size: pkg.size,
            repo: "citadel/core".to_string(),
            reason: "auto".to_string(),
        });
    }

    Ok(())
}
