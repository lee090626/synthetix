//! Project loading and module linking for Synthetix v2.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axiom_ami::Expr;
use axiom_parser::{
    Component, Contract, Import, ImportCache, MAX_EXPR_DEPTH, MAX_EXPR_NODES, Module, Page,
    PageElement, RecordDef, Reducer, Span, SpecExpr, Type,
};

/// The longest chain of rules calling rules (`a` uses `b`, which uses `c`,
/// ...). Ordering and inlining walk the chain recursively, so it bounds their
/// stack; the expression limits bound what inlining builds.
const MAX_CALL_CHAIN: usize = 64;

/// The longest chain of files that import the next. Loading follows the
/// chain recursively, so this bounds its stack.
const MAX_IMPORT_CHAIN: usize = 64;

fn import_chain_too_long(path: &Path) -> String {
    format!(
        "{}: more than {MAX_IMPORT_CHAIN} files import one another in a chain; shorten the chain",
        path.display()
    )
}

fn call_chain_too_long(name: &str) -> String {
    format!(
        "{name} is part of a chain of more than {MAX_CALL_CHAIN} rules that each use the next (a uses b, which uses c, ...); shorten the chain"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub root: PathBuf,
    pub entry: PathBuf,
    pub target: String,
    /// `emit = "js"`: the language `axiom build` writes library files for
    /// when no `--emit` flag is given. Checked by the CLI, which knows the names.
    pub emit: Option<String>,
    pub storage_schema_version: u32,
}

#[derive(Debug, Clone)]
pub struct LinkedContract {
    pub source: PathBuf,
    pub contract: Contract,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContractId {
    pub source: PathBuf,
    pub name: String,
}

impl From<&LinkedContract> for ContractId {
    fn from(linked: &LinkedContract) -> Self {
        Self {
            source: linked.source.clone(),
            name: linked.contract.name.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LinkedPage {
    pub source: PathBuf,
    pub page: Page,
    /// Text states a rule takes as a type (`bonus(grade)`): the page shows
    /// the type's values for them and passes each text as its place.
    pub text_choices: Vec<(String, axiom_parser::ChoiceType)>,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub config: ProjectConfig,
    pub contracts: Vec<LinkedContract>,
    /// Original contract summaries retained for compositional verification.
    pub verification_summaries: Vec<LinkedContract>,
    /// Imported signatures keyed by the importing module and local name.
    pub verification_callees: HashMap<PathBuf, HashMap<String, Contract>>,
    /// Imported contract identities keyed by the importing module and local name.
    pub verification_callee_ids: HashMap<PathBuf, HashMap<String, ContractId>>,
    /// Dependency-first order for verifying summaries.
    pub verification_order: Vec<ContractId>,
    /// Exact source bytes used to parse each module, for sound incremental proof keys.
    pub source_contents: HashMap<PathBuf, Arc<[u8]>>,
    pub pages: Vec<LinkedPage>,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RetainedLoadStats {
    pub modules_parsed: usize,
    pub modules_reused: usize,
    pub contracts_relinked: usize,
    pub contracts_reused: usize,
    pub pages_relinked: usize,
    pub pages_reused: usize,
    pub affected_modules: Vec<PathBuf>,
}

#[derive(Default, Clone)]
pub struct RetainedProjectLoader {
    state: Option<RetainedState>,
    watch_paths: Vec<PathBuf>,
}

#[derive(Clone)]
struct RetainedState {
    config: ProjectConfig,
    modules: HashMap<PathBuf, ModuleInfo>,
    project: Project,
}

impl RetainedProjectLoader {
    /// Paths observed during the most recent load attempt, including unresolved imports.
    pub fn watch_paths(&self) -> &[PathBuf] {
        &self.watch_paths
    }

    /// Loads a fresh project graph while retaining byte-identical parse and link products.
    /// The ordinary `load` function remains the cold, stateless reference path.
    pub fn load(
        &mut self,
        config_path: impl AsRef<Path>,
    ) -> Result<(Project, RetainedLoadStats), String> {
        self.watch_paths.clear();
        push_watch_path(&mut self.watch_paths, config_path.as_ref().to_path_buf());
        let config = parse_config(config_path.as_ref())?;
        let previous = self.state.as_ref();
        let mut modules = Vec::new();
        let mut visiting = Vec::new();
        let mut stats = RetainedLoadStats::default();
        let mut caches = LoadCaches {
            root: canonical(&config.root)?,
            ..LoadCaches::default()
        };
        visit_module_retained(
            &config.entry,
            &mut modules,
            &mut visiting,
            previous.map(|state| &state.modules),
            &mut stats,
            &mut self.watch_paths,
            &mut caches,
        )?;
        for path in caches.fingerprints.keys() {
            push_watch_path(&mut self.watch_paths, path.clone());
        }

        let current_modules = modules
            .iter()
            .cloned()
            .map(|module| (module.path.clone(), module))
            .collect::<HashMap<_, _>>();
        let mut affected = affected_modules(previous, &config, &current_modules);
        let global_relink = previous.is_none_or(|state| {
            global_declarations(&state.modules) != global_declarations(&current_modules)
        });
        if global_relink {
            affected.extend(current_modules.keys().cloned());
            if let Some(state) = previous {
                affected.extend(state.modules.keys().cloned());
            }
        }
        stats.affected_modules = affected.iter().cloned().collect();
        stats.affected_modules.sort();

        let project = link_project_retained(
            config.clone(),
            modules,
            previous.map(|state| &state.project),
            &affected,
            &mut stats,
        )?;
        self.state = Some(RetainedState {
            config,
            modules: current_modules,
            project: project.clone(),
        });
        Ok((project, stats))
    }
}

impl Project {
    /// Verifies a linked contract against the project's closed contract summaries.
    pub fn verify_compositional(
        &self,
        linked: &LinkedContract,
        candidate: &Expr,
    ) -> Result<axiom_verify::CompositionalProof, String> {
        let summaries = self.all_linked_summaries();
        self.verify_compositional_with_verified_summaries(linked, candidate, &summaries)
    }

    /// Verifies a source summary using only dependency summaries already accepted by the caller.
    pub fn verify_compositional_with_verified_summaries(
        &self,
        linked: &LinkedContract,
        candidate: &Expr,
        verified_summaries: &HashMap<ContractId, Contract>,
    ) -> Result<axiom_verify::CompositionalProof, String> {
        let summary = self.source_summary(linked)?;
        let callees = self.verified_callees(linked, verified_summaries)?;
        axiom_verify::verify_compositional(&summary.contract, candidate, &callees)
    }

    fn source_summary(&self, linked: &LinkedContract) -> Result<&LinkedContract, String> {
        self.verification_summaries
            .iter()
            .find(|item| item.source == linked.source && item.contract.name == linked.contract.name)
            .ok_or_else(|| format!("missing verification summary: {}", linked.contract.name))
    }

    pub fn verification_summary(&self, id: &ContractId) -> Option<&LinkedContract> {
        self.verification_summaries
            .iter()
            .find(|linked| ContractId::from(*linked) == *id)
    }

    pub fn verification_dependencies(
        &self,
        linked: &LinkedContract,
    ) -> Result<Vec<(String, ContractId)>, String> {
        let summary = self.source_summary(linked)?;
        let mut dependencies = Vec::new();
        for clause in summary
            .contract
            .requires
            .iter()
            .chain(&summary.contract.ensures)
        {
            collect_contract_dependencies(clause, None, &mut dependencies);
        }
        let mut names = dependencies
            .into_iter()
            .map(|dependency| dependency.call_name)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();

        let identities = self.verification_callee_ids.get(&linked.source);
        names
            .into_iter()
            .map(|name| {
                let id = identities
                    .and_then(|identities| identities.get(&name))
                    .cloned()
                    .ok_or_else(|| {
                        format!("unknown callee `{name}` in {}", linked.contract.name)
                    })?;
                Ok((name, id))
            })
            .collect()
    }

    fn all_linked_summaries(&self) -> HashMap<ContractId, Contract> {
        self.contracts
            .iter()
            .map(|linked| (ContractId::from(linked), linked.contract.clone()))
            .collect()
    }

    fn verified_callees(
        &self,
        linked: &LinkedContract,
        verified_summaries: &HashMap<ContractId, Contract>,
    ) -> Result<HashMap<String, Contract>, String> {
        let signatures = self.verification_callees.get(&linked.source);
        let mut callees = HashMap::new();
        for (name, id) in self.verification_dependencies(linked)? {
            if let Some(contract) = verified_summaries.get(&id) {
                callees.insert(name, contract.clone());
                continue;
            }
            if let Some(signature) = signatures
                .and_then(|signatures| signatures.get(&name))
                .filter(|contract| contract.kind == axiom_parser::DeclarationKind::Extern)
            {
                callees.insert(name, signature.clone());
                continue;
            }
            return Err(format!(
                "unverified callee summary `{name}` required by `{}`",
                linked.contract.name
            ));
        }
        Ok(callees)
    }
}

type ContractKey = (PathBuf, String);

#[derive(Debug, Clone)]
struct Definition {
    contract: Contract,
}

#[derive(Debug, Clone)]
struct ModuleInfo {
    path: PathBuf,
    module: Module,
    source_contents: Arc<[u8]>,
    /// See [`file_fingerprint`]: the module's parse can only change with it.
    fingerprint: u64,
}

#[derive(Debug, Clone)]
struct ContractDependency {
    call_name: String,
    span: Option<Span>,
}

/// Loads a project from `synthetix.toml` and links every imported module.
pub fn load(config_path: impl AsRef<Path>) -> Result<Project, String> {
    let config_path = config_path.as_ref();
    let config = parse_config(config_path)?;
    let mut modules = Vec::new();
    let mut visiting = Vec::new();
    let mut imports = ImportCache::default();
    let root = canonical(&config.root)?;
    visit_module(
        &config.entry,
        &mut modules,
        &mut visiting,
        &mut imports,
        &root,
    )?;
    link_project(config, modules)
}

/// Finds `synthetix.toml` in the supplied directory or one of its parents.
pub fn find_config(start: impl AsRef<Path>) -> Result<PathBuf, String> {
    let mut current = start.as_ref().to_path_buf();
    if current.is_file() {
        current = current
            .parent()
            .ok_or_else(|| "cannot determine project directory".to_string())?
            .to_path_buf();
    }

    loop {
        let candidate = current.join("synthetix.toml");
        if candidate.is_file() {
            return Ok(candidate);
        }
        if !current.pop() {
            break;
        }
    }

    Err(format!(
        "cannot find synthetix.toml from {}",
        start.as_ref().display()
    ))
}

/// Drops a `#` comment, keeping `#` inside quoted values.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    for (index, ch) in line.char_indices() {
        match (ch, quote) {
            ('"' | '\'', None) => quote = Some(ch),
            (c, Some(q)) if c == q => quote = None,
            ('#', None) => return &line[..index],
            _ => {}
        }
    }
    line
}

/// The `[project]` settings alone, without loading the modules.
pub fn read_config(path: impl AsRef<Path>) -> Result<ProjectConfig, String> {
    parse_config(path.as_ref())
}

fn parse_config(path: &Path) -> Result<ProjectConfig, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let root = path
        .parent()
        .ok_or_else(|| format!("cannot determine root for {}", path.display()))?
        .to_path_buf();
    let mut in_project = false;
    let mut entry = None;
    let mut target = None;
    let mut emit = None;
    let mut storage_schema_version = 1;

    for (index, raw_line) in contents.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_project = line == "[project]";
            continue;
        }
        if !in_project {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "{}:{}: expected key = value",
                path.display(),
                index + 1
            ));
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        match key.trim() {
            "entry" => entry = Some(value.to_string()),
            "target" => target = Some(value.to_string()),
            "emit" => emit = Some(value.to_string()),
            "storage_schema_version" => {
                storage_schema_version = value.parse().map_err(|_| {
                    format!(
                        "{}:{}: storage_schema_version must be a positive integer",
                        path.display(),
                        index + 1
                    )
                })?;
                if storage_schema_version == 0 {
                    return Err(format!(
                        "{}:{}: storage_schema_version must be a positive integer",
                        path.display(),
                        index + 1
                    ));
                }
            }
            other => {
                return Err(format!(
                    "{}:{}: unknown project setting: {other}",
                    path.display(),
                    index + 1
                ));
            }
        }
    }

    let entry = entry.ok_or_else(|| {
        format!(
            "{}: [project] entry is required; example: entry = \"main.ax\"",
            path.display()
        )
    })?;
    let target = target.unwrap_or_else(|| "web".to_string());
    if target != "web" {
        return Err(format!(
            "unsupported target '{target}'; v2 currently supports only web"
        ));
    }

    inside_folder(&entry)?;
    let entry = root.join(entry);
    Ok(ProjectConfig {
        root,
        entry,
        target,
        emit,
        storage_schema_version,
    })
}

fn visit_module(
    path: &Path,
    modules: &mut Vec<ModuleInfo>,
    visiting: &mut Vec<PathBuf>,
    cache: &mut ImportCache<PathBuf>,
    root: &Path,
) -> Result<(), String> {
    let path = canonical(path)?;
    within(root, &path)?;
    if modules.iter().any(|module| module.path == path) {
        return Ok(());
    }
    if visiting.contains(&path) {
        let cycle = visiting
            .iter()
            .chain(std::iter::once(&path))
            .map(|item| item.display().to_string())
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("circular import: {cycle}"));
    }
    if visiting.len() >= MAX_IMPORT_CHAIN {
        return Err(import_chain_too_long(&path));
    }

    visiting.push(path.clone());
    let source = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    axiom_parser::simple::check_user_syntax(&source)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let module = parse_at(&path, &source, cache, root)?;
    let source_contents = Arc::<[u8]>::from(source.as_bytes());
    let imports = module.imports.clone();
    for import in &imports {
        let imported = resolve_import(&path, import)?;
        visit_module(&imported, modules, visiting, cache, root)?;
    }
    visiting.pop();
    modules.push(ModuleInfo {
        path,
        module,
        source_contents,
        fingerprint: 0,
    });
    Ok(())
}

/// What one load keeps between modules: file fingerprints and expanded `from`
/// files. Both are valid for one load only.
#[derive(Default)]
struct LoadCaches {
    /// The project folder, canonical: every file read must resolve inside it.
    root: PathBuf,
    fingerprints: HashMap<PathBuf, u64>,
    imports: ImportCache<PathBuf>,
}

/// Parses the module at `path` from `source`; its `from` lines resolve from
/// its folder.
fn parse_at(
    path: &Path,
    source: &str,
    imports: &mut ImportCache<PathBuf>,
    root: &Path,
) -> Result<Module, String> {
    axiom_parser::parse_module_with(
        source,
        &path.to_path_buf(),
        &|base: &PathBuf, file: &str| read_from(root, base, file),
        imports,
    )
    .map_err(|error| format!("{}: {error}", path.display()))
}

/// A hash of the text of `path` and, transitively, of the files its `from`
/// lines name, read from disk. A module's parse can only change when its
/// fingerprint does. `memo` keeps each file's hash for one load, so each file
/// is read once per load.
fn file_fingerprint(
    path: &Path,
    memo: &mut HashMap<PathBuf, u64>,
    visiting: &mut Vec<PathBuf>,
) -> u64 {
    if let Some(known) = memo.get(path) {
        return *known;
    }
    let text = fs::read_to_string(path).ok();
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    // Past `MAX_IMPORT_CHAIN` files the load fails anyway (the chain is
    // refused when the files are parsed), so stop following the chain there:
    // a fingerprint is used only by a load that succeeds.
    if let Some(text) = &text
        && !visiting.iter().any(|item| item == path)
        && visiting.len() < MAX_IMPORT_CHAIN
    {
        visiting.push(path.to_path_buf());
        for file in axiom_parser::from_files(text) {
            if let Ok(target) = from_path(path, &file) {
                let target = fs::canonicalize(&target).unwrap_or(target);
                file_fingerprint(&target, memo, visiting).hash(&mut hasher);
            }
        }
        visiting.pop();
    }
    let value = hasher.finish();
    memo.insert(path.to_path_buf(), value);
    value
}

fn visit_module_retained(
    path: &Path,
    modules: &mut Vec<ModuleInfo>,
    visiting: &mut Vec<PathBuf>,
    previous: Option<&HashMap<PathBuf, ModuleInfo>>,
    stats: &mut RetainedLoadStats,
    watch_paths: &mut Vec<PathBuf>,
    caches: &mut LoadCaches,
) -> Result<(), String> {
    push_watch_path(watch_paths, path.to_path_buf());
    let path = canonical(path)?;
    within(&caches.root, &path)?;
    push_watch_path(watch_paths, path.clone());
    if modules.iter().any(|module| module.path == path) {
        return Ok(());
    }
    if visiting.contains(&path) {
        let cycle = visiting
            .iter()
            .chain(std::iter::once(&path))
            .map(|item| item.display().to_string())
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("circular import: {cycle}"));
    }
    if visiting.len() >= MAX_IMPORT_CHAIN {
        return Err(import_chain_too_long(&path));
    }

    visiting.push(path.clone());
    let source = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let fingerprint = file_fingerprint(&path, &mut caches.fingerprints, &mut Vec::new());
    let cached = previous
        .and_then(|cache| cache.get(&path))
        .filter(|module| module.fingerprint == fingerprint);
    let (module, source_contents) = if let Some(cached) = cached {
        stats.modules_reused += 1;
        (cached.module.clone(), Arc::clone(&cached.source_contents))
    } else {
        stats.modules_parsed += 1;
        axiom_parser::simple::check_user_syntax(&source)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let module = parse_at(&path, &source, &mut caches.imports, &caches.root)?;
        (module, Arc::<[u8]>::from(source.as_bytes()))
    };
    for import in &module.imports {
        push_watch_path(watch_paths, import_candidate_path(&path, import)?);
        let imported = resolve_import(&path, import)?;
        visit_module_retained(
            &imported,
            modules,
            visiting,
            previous,
            stats,
            watch_paths,
            caches,
        )?;
    }
    visiting.pop();
    modules.push(ModuleInfo {
        path,
        module,
        source_contents,
        fingerprint,
    });
    Ok(())
}

fn push_watch_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

fn affected_modules(
    previous: Option<&RetainedState>,
    config: &ProjectConfig,
    current: &HashMap<PathBuf, ModuleInfo>,
) -> HashSet<PathBuf> {
    let Some(previous) = previous else {
        return current.keys().cloned().collect();
    };
    let old = &previous.modules;
    let mut affected = HashSet::new();
    for (path, module) in current {
        if old.get(path).is_none_or(|cached| {
            cached.source_contents.as_ref() != module.source_contents.as_ref()
                || cached.fingerprint != module.fingerprint
        }) {
            affected.insert(path.clone());
        }
    }
    affected.extend(
        old.keys()
            .filter(|path| !current.contains_key(*path))
            .cloned(),
    );
    if previous.config.entry != config.entry {
        if let Ok(path) = canonical(&previous.config.entry) {
            affected.insert(path);
        }
        if let Ok(path) = canonical(&config.entry) {
            affected.insert(path);
        }
    }

    let mut reverse = HashMap::<PathBuf, HashSet<PathBuf>>::new();
    for modules in [old, current] {
        for module in modules.values() {
            for import in &module.module.imports {
                if let Ok(target) = resolve_import(&module.path, import) {
                    reverse
                        .entry(target)
                        .or_default()
                        .insert(module.path.clone());
                }
            }
        }
    }
    let mut pending = affected.iter().cloned().collect::<Vec<_>>();
    while let Some(path) = pending.pop() {
        if let Some(importers) = reverse.get(&path) {
            for importer in importers {
                if affected.insert(importer.clone()) {
                    pending.push(importer.clone());
                }
            }
        }
    }
    affected
}

fn global_declarations(modules: &HashMap<PathBuf, ModuleInfo>) -> Vec<String> {
    let mut declarations = modules
        .values()
        .flat_map(|module| {
            module
                .module
                .records
                .iter()
                .map(|record| format!("record:{record:?}"))
                .chain(
                    module
                        .module
                        .components
                        .iter()
                        .map(|component| format!("component:{component:?}")),
                )
        })
        .collect::<Vec<_>>();
    declarations.sort();
    declarations
}

/// The field rules of the rule `name` in `target` when it answers a record
/// (`quote` is `quote__goods`, `quote__tax`); none otherwise.
fn record_answer_fields(modules: &[ModuleInfo], target: &Path, name: &str) -> Vec<String> {
    modules
        .iter()
        .filter(|module| module.path.as_path() == target)
        .flat_map(|module| module.module.contracts.iter())
        .find_map(|contract| {
            contract
                .record_answer
                .as_ref()
                .filter(|answer| answer.name == name)
        })
        .map(|answer| answer.fields.iter().map(|(_, rule)| rule.clone()).collect())
        .unwrap_or_default()
}

fn resolve_import(source: &Path, import: &Import) -> Result<PathBuf, String> {
    let path = import_candidate_path(source, import)?;
    if !path.is_file() {
        return Err(format!(
            "{}:{}: imported file not found: {}",
            source.display(),
            import.span.line,
            path.display()
        ));
    }
    canonical(&path)
}

/// Rejects a name that leaves its folder (`..`, a root or a drive prefix), so
/// `from` lines and the entry read only files inside the project.
fn inside_folder(name: &str) -> Result<(), String> {
    let leaves = Path::new(name).components().any(|part| {
        matches!(
            part,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    if leaves {
        return Err(format!("`{name}` must name a file inside its folder"));
    }
    Ok(())
}

/// Where `file`, written after `from` in the file at `source`, is.
fn from_path(source: &Path, file: &str) -> Result<PathBuf, String> {
    inside_folder(file)?;
    let mut path = source
        .parent()
        .ok_or_else(|| format!("cannot determine parent of {}", source.display()))?
        .join(file);
    if path.extension().is_none() {
        path.set_extension("ax");
    }
    Ok(path)
}

/// The source of `file`, written after `from` in the file at `source`, and
/// that file's own path: its `from` lines resolve from its folder.
fn read_from(root: &Path, source: &Path, file: &str) -> Result<(String, PathBuf), String> {
    let path = canonical(&from_path(source, file)?)?;
    within(root, &path)?;
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    Ok((text, path))
}

/// Rejects a file whose real location (symlinks resolved) is outside `root`,
/// the canonical project folder.
fn within(root: &Path, real: &Path) -> Result<(), String> {
    if real.starts_with(root) {
        return Ok(());
    }
    Err(format!("{} is outside the project folder", real.display()))
}

fn import_candidate_path(source: &Path, import: &Import) -> Result<PathBuf, String> {
    inside_folder(&import.path)?;
    let mut path = source
        .parent()
        .ok_or_else(|| format!("cannot determine parent of {}", source.display()))?
        .join(&import.path);
    if path.extension().is_none() {
        path.set_extension("ax");
    }
    Ok(path)
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    fs::canonicalize(path).map_err(|error| format!("cannot resolve {}: {error}", path.display()))
}

fn link_project(config: ProjectConfig, modules: Vec<ModuleInfo>) -> Result<Project, String> {
    let mut stats = RetainedLoadStats::default();
    link_project_retained(config, modules, None, &HashSet::new(), &mut stats)
}

fn link_project_retained(
    config: ProjectConfig,
    modules: Vec<ModuleInfo>,
    previous: Option<&Project>,
    affected: &HashSet<PathBuf>,
    stats: &mut RetainedLoadStats,
) -> Result<Project, String> {
    let mut definitions = HashMap::<ContractKey, Definition>::new();
    let mut module_paths = HashSet::new();
    let mut records = HashMap::<String, RecordDef>::new();
    let mut components = HashMap::<String, Component>::new();
    for module in &modules {
        module_paths.insert(module.path.clone());
        for record in &module.module.records {
            if records
                .insert(record.name.clone(), record.clone())
                .is_some()
            {
                return Err(format!(
                    "{}: duplicate record: {}",
                    module.path.display(),
                    record.name
                ));
            }
        }
        for component in &module.module.components {
            if components
                .insert(component.name.clone(), component.clone())
                .is_some()
            {
                return Err(format!(
                    "{}: duplicate component: {}",
                    module.path.display(),
                    component.name
                ));
            }
        }
        for contract in &module.module.contracts {
            let key = (module.path.clone(), contract.name.clone());
            if definitions
                .insert(
                    key.clone(),
                    Definition {
                        contract: contract.clone(),
                    },
                )
                .is_some()
            {
                return Err(format!(
                    "{}: duplicate contract: {}",
                    module.path.display(),
                    contract.name
                ));
            }
        }
    }

    let mut scopes = HashMap::<PathBuf, HashMap<String, ContractKey>>::new();
    for module in &modules {
        let scope = scopes.entry(module.path.clone()).or_default();
        for contract in &module.module.contracts {
            scope.insert(
                contract.name.clone(),
                (module.path.clone(), contract.name.clone()),
            );
        }
        for import in &module.module.imports {
            let target = resolve_import(&module.path, import)?;
            if !module_paths.contains(&target) {
                return Err(format!(
                    "{}: imported module was not loaded",
                    target.display()
                ));
            }
            // Each entry is (name here, name in `target`). A rule with an answer
            // per item (`to_pay`) is `to_pay_1` .. `to_pay_N`; a rule answering a
            // record is one rule per field (`quote__goods`), named after the alias.
            let names: Vec<(String, String)> = import
                .names
                .iter()
                .zip(&import.aliases)
                .flat_map(|(name, alias)| {
                    let local = alias.clone().unwrap_or_else(|| name.clone());
                    if definitions.contains_key(&(target.clone(), name.clone())) {
                        return vec![(local, name.clone())];
                    }
                    let items: Vec<(String, String)> = (1..)
                        .map(|item| (format!("{local}_{item}"), format!("{name}_{item}")))
                        .take_while(|(_, original)| {
                            definitions.contains_key(&(target.clone(), original.clone()))
                        })
                        .collect();
                    if !items.is_empty() {
                        return items;
                    }
                    let fields = record_answer_fields(&modules, &target, name);
                    if fields.is_empty() {
                        // A list rule is imported as its core, which the importing
                        // file calls (see `lists::rewrite_imported`).
                        if definitions.contains_key(&(target.clone(), format!("{name}__core"))) {
                            return vec![(format!("{local}__core"), format!("{name}__core"))];
                        }
                        return vec![(local, name.clone())];
                    }
                    fields
                        .into_iter()
                        .map(|field| {
                            let suffix = field.strip_prefix(name.as_str()).unwrap_or_default();
                            (format!("{local}{suffix}"), field)
                        })
                        .collect()
                })
                .collect();
            for (local, name) in &names {
                let key = (target.clone(), name.clone());
                let Some(definition) = definitions.get(&key) else {
                    return Err(format!(
                        "{}:{}: imported contract not found: {name}",
                        module.path.display(),
                        import.span.line
                    ));
                };
                if !definition.contract.exported {
                    return Err(format!(
                        "{}:{}: contract {name} is not exported",
                        module.path.display(),
                        import.span.line
                    ));
                }
                if scope.insert(local.clone(), key).is_some() {
                    return Err(format!(
                        "{}:{}: duplicate imported name: {local}",
                        module.path.display(),
                        import.span.line
                    ));
                }
            }
        }
    }

    let verification_order = verification_order(&definitions, &scopes)?;
    let verification_callee_ids = scopes
        .iter()
        .map(|(source, scope)| {
            let ids = scope
                .iter()
                .map(|(name, key)| {
                    (
                        name.clone(),
                        ContractId {
                            source: key.0.clone(),
                            name: key.1.clone(),
                        },
                    )
                })
                .collect();
            (source.clone(), ids)
        })
        .collect();

    let mut cache = HashMap::new();
    let verification_callees = scopes
        .iter()
        .map(|(source, scope)| {
            let callees = scope
                .iter()
                .filter_map(|(name, key)| {
                    definitions
                        .get(key)
                        .map(|definition| (name.clone(), definition.contract.clone()))
                })
                .collect();
            (source.clone(), callees)
        })
        .collect();
    let mut contracts = Vec::new();
    let mut verification_summaries = Vec::new();
    let previous_contracts = previous
        .map(|project| {
            project
                .contracts
                .iter()
                .map(|linked| (ContractId::from(linked), linked))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    for module in &modules {
        for contract in &module.module.contracts {
            let key = (module.path.clone(), contract.name.clone());
            let id = ContractId {
                source: module.path.clone(),
                name: contract.name.clone(),
            };
            verification_summaries.push(LinkedContract {
                source: module.path.clone(),
                contract: contract.clone(),
            });
            let linked = if !affected.contains(&module.path)
                && let Some(previous) = previous_contracts.get(&id)
            {
                stats.contracts_reused += 1;
                previous.contract.clone()
            } else {
                stats.contracts_relinked += 1;
                let linked =
                    expand_contract(&key, &definitions, &scopes, &mut cache, &mut Vec::new())
                        .map_err(|error| format!("{}: {error}", module.path.display()))?
                        .as_ref()
                        .clone();
                axiom_parser::validate_source(
                    &linked,
                    &String::from_utf8_lossy(&module.source_contents),
                )
                .map_err(|error| format!("{}: {error}", module.path.display()))?;
                linked
            };
            contracts.push(LinkedContract {
                source: module.path.clone(),
                contract: linked,
            });
        }
    }

    let mut pages = Vec::new();
    for module in &modules {
        if !affected.contains(&module.path)
            && let Some(previous) = previous
        {
            let reused = previous
                .pages
                .iter()
                .filter(|page| page.source == module.path)
                .cloned()
                .collect::<Vec<_>>();
            stats.pages_reused += reused.len();
            pages.extend(reused);
            continue;
        }
        for page in &module.module.pages {
            stats.pages_relinked += 1;
            let mut page = page.clone();
            expand_components(&mut page, &components, &module.path)?;
            let text_choices = validate_page(
                &page,
                &module.path,
                scopes.get(&module.path),
                &definitions,
                &records,
            )?;
            pages.push(LinkedPage {
                source: module.path.clone(),
                page,
                text_choices,
            });
        }
    }

    let source_contents = modules
        .iter()
        .map(|module| (module.path.clone(), Arc::clone(&module.source_contents)))
        .collect();
    let files = modules.iter().map(|module| module.path.clone()).collect();

    Ok(Project {
        config,
        contracts,
        verification_summaries,
        verification_callees,
        verification_callee_ids,
        verification_order,
        source_contents,
        pages,
        files,
    })
}

fn verification_order(
    definitions: &HashMap<ContractKey, Definition>,
    scopes: &HashMap<PathBuf, HashMap<String, ContractKey>>,
) -> Result<Vec<ContractId>, String> {
    fn visit(
        key: &ContractKey,
        definitions: &HashMap<ContractKey, Definition>,
        scopes: &HashMap<PathBuf, HashMap<String, ContractKey>>,
        visiting: &mut Vec<ContractKey>,
        visited: &mut HashMap<ContractKey, usize>,
        ordered: &mut Vec<ContractId>,
    ) -> Result<usize, String> {
        // The length of the longest chain of calls starting at `key`.
        if let Some(chain) = visited.get(key) {
            return Ok(*chain);
        }
        let definition = definitions
            .get(key)
            .ok_or_else(|| format!("contract not found: {}", key.1))?;
        // The open calls are a chain ending here: stop before the stack
        // grows past the limit the finished chain is checked against below.
        if visiting.len() >= MAX_CALL_CHAIN {
            return Err(format!(
                "{}: {}",
                key.0.display(),
                call_chain_too_long(&key.1)
            ));
        }
        visiting.push(key.clone());
        let mut chain = 1;
        let mut dependencies = Vec::new();
        for (clauses, spans) in [
            (
                &definition.contract.requires,
                &definition.contract.requires_spans,
            ),
            (
                &definition.contract.ensures,
                &definition.contract.ensures_spans,
            ),
        ] {
            for (index, clause) in clauses.iter().enumerate() {
                collect_contract_dependencies(clause, spans.get(index).copied(), &mut dependencies);
            }
        }
        let scope = scopes
            .get(&key.0)
            .ok_or_else(|| format!("missing module scope: {}", key.0.display()))?;
        for dependency in dependencies {
            let Some(target) = scope.get(&dependency.call_name) else {
                let (line, column) = dependency
                    .span
                    .map(|span| (span.line, span.column))
                    .unwrap_or((1, 1));
                return Err(format!(
                    "{}:{line}:{column}: unknown contract call `{}` in `{}`",
                    key.0.display(),
                    dependency.call_name,
                    key.1
                ));
            };
            if let Some(cycle_start) = visiting.iter().position(|item| item == target) {
                let chain = visiting[cycle_start..]
                    .iter()
                    .map(|item| item.1.as_str())
                    .chain(std::iter::once(target.1.as_str()))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let (line, column) = dependency
                    .span
                    .map(|span| (span.line, span.column))
                    .unwrap_or((1, 1));
                return Err(format!(
                    "{}:{line}:{column}: circular contract call: {chain} (caller={}, callee={}, call_chain={chain})",
                    key.0.display(),
                    key.1,
                    dependency.call_name
                ));
            }
            if let Some(callee) = definitions.get(target)
                && !callee.contract.labels.is_empty()
            {
                return Err(format!(
                    "{}: {} uses {}, which answers with text that only a page can show",
                    key.0.display(),
                    key.1,
                    dependency.call_name
                ));
            }
            // shortcut: a 32-bit rule cannot call a 64-bit one or back; add
            // widening calls when a project needs to mix them.
            if let Some(callee) = definitions.get(target)
                && callee.contract.wide != definition.contract.wide
            {
                return Err(format!(
                    "{}: {} and {} must both use `with big numbers` or neither",
                    key.0.display(),
                    key.1,
                    dependency.call_name
                ));
            }
            // Calls within one file convert between places when parsed.
            if let Some(callee) = definitions.get(target)
                && target.0 != key.0
                && callee.contract.decimals != definition.contract.decimals
            {
                return Err(format!(
                    "{}: {} has {} decimal places but uses {} from another file, which has {}; give both the same `with N decimals`",
                    key.0.display(),
                    key.1,
                    definition.contract.decimals,
                    dependency.call_name,
                    callee.contract.decimals
                ));
            }
            let below = visit(target, definitions, scopes, visiting, visited, ordered)?;
            chain = chain.max(below + 1);
        }
        if chain > MAX_CALL_CHAIN {
            return Err(format!(
                "{}: {}",
                key.0.display(),
                call_chain_too_long(&key.1)
            ));
        }
        visiting.pop();
        visited.insert(key.clone(), chain);
        ordered.push(ContractId {
            source: key.0.clone(),
            name: key.1.clone(),
        });
        Ok(chain)
    }

    let mut roots = definitions.keys().cloned().collect::<Vec<_>>();
    roots.sort();
    let mut visiting = Vec::new();
    let mut visited = HashMap::new();
    let mut ordered = Vec::with_capacity(roots.len());
    for key in roots {
        visit(
            &key,
            definitions,
            scopes,
            &mut visiting,
            &mut visited,
            &mut ordered,
        )?;
    }
    Ok(ordered)
}

fn collect_contract_dependencies(
    expr: &SpecExpr,
    span: Option<Span>,
    dependencies: &mut Vec<ContractDependency>,
) {
    if let SpecExpr::Call(name, _) = expr {
        // The target is resolved against the caller's scope during graph traversal.
        dependencies.push(ContractDependency {
            call_name: name.clone(),
            span,
        });
    }
    for child in expr.children() {
        collect_contract_dependencies(child, span, dependencies);
    }
}

fn expand_contract(
    key: &ContractKey,
    definitions: &HashMap<ContractKey, Definition>,
    scopes: &HashMap<PathBuf, HashMap<String, ContractKey>>,
    cache: &mut HashMap<ContractKey, Arc<Contract>>,
    stack: &mut Vec<ContractKey>,
) -> Result<Arc<Contract>, String> {
    // Shared, not copied: a rule used many times would otherwise be cloned
    // in full for each use.
    if let Some(contract) = cache.get(key) {
        return Ok(Arc::clone(contract));
    }
    if stack.contains(key) {
        return Err(format!("circular contract call: {}", key.1));
    }
    if stack.len() >= MAX_CALL_CHAIN {
        return Err(call_chain_too_long(&key.1));
    }
    let Some(definition) = definitions.get(key) else {
        return Err(format!("contract not found: {}", key.1));
    };
    let scope = scopes
        .get(&key.0)
        .ok_or_else(|| format!("missing module scope: {}", key.0.display()))?;
    stack.push(key.clone());
    // Link the rules this one calls first, while this call's stack is still
    // shallow. Otherwise each callee would be linked from deep inside this
    // rule's tree walk, and a chain of tall rules would stack every walk.
    let mut dependencies = Vec::new();
    for clause in definition
        .contract
        .requires
        .iter()
        .chain(&definition.contract.ensures)
        .chain(definition.contract.hints.iter().flat_map(|hint| &hint.args))
    {
        collect_contract_dependencies(clause, None, &mut dependencies);
    }
    for dependency in dependencies {
        if let Some(target) = scope.get(&dependency.call_name)
            && definitions
                .get(target)
                .is_some_and(|callee| callee.contract.kind != axiom_parser::DeclarationKind::Extern)
        {
            expand_contract(target, definitions, scopes, cache, stack)?;
        }
    }
    let mut linked = definition.contract.clone();
    linked.requires = linked
        .requires
        .iter()
        .map(|expr| expand_expr(expr, scope, definitions, scopes, cache, stack))
        .collect::<Result<_, _>>()?;
    linked.ensures = linked
        .ensures
        .iter()
        .map(|expr| expand_expr(expr, scope, definitions, scopes, cache, stack))
        .collect::<Result<_, _>>()?;
    for hint in &mut linked.hints {
        hint.args = hint
            .args
            .iter()
            .map(|expr| expand_expr(expr, scope, definitions, scopes, cache, stack))
            .collect::<Result<_, _>>()?;
    }
    stack.pop();
    let linked = Arc::new(linked);
    cache.insert(key.clone(), Arc::clone(&linked));
    Ok(linked)
}

/// Inlines every rule call in `expr`. Fails, before building it, when the
/// result would pass [`MAX_EXPR_NODES`] or [`MAX_EXPR_DEPTH`].
fn expand_expr(
    expr: &SpecExpr,
    scope: &HashMap<String, ContractKey>,
    definitions: &HashMap<ContractKey, Definition>,
    scopes: &HashMap<PathBuf, HashMap<String, ContractKey>>,
    cache: &mut HashMap<ContractKey, Arc<Contract>>,
    stack: &mut Vec<ContractKey>,
) -> Result<SpecExpr, String> {
    expand_measured(expr, scope, definitions, scopes, cache, stack).map(|(expr, _)| expr)
}

/// Node count and height of an expression, and whether it holds an inlined
/// rule call: the node limit is for what inlining builds, the height limit
/// for every expression.
#[derive(Clone, Copy)]
struct Size {
    nodes: usize,
    height: usize,
    inlined: bool,
}

impl Size {
    /// Recursive: call only on a tree no taller than [`MAX_EXPR_DEPTH`].
    fn of(expr: &SpecExpr) -> Size {
        expr.children().fold(
            Size {
                nodes: 1,
                height: 1,
                inlined: false,
            },
            |size, child| {
                let child = Size::of(child);
                Size {
                    nodes: size.nodes.saturating_add(child.nodes),
                    height: size.height.max(child.height + 1),
                    inlined: false,
                }
            },
        )
    }

    fn check(self, name: &str) -> Result<Size, String> {
        if (self.inlined && self.nodes > MAX_EXPR_NODES) || self.height > MAX_EXPR_DEPTH {
            return Err(format!(
                "{name} is too large once the rules it uses are written out in place (more than {MAX_EXPR_NODES} parts or {MAX_EXPR_DEPTH} levels); use each rule fewer times, or split the work into smaller rules"
            ));
        }
        Ok(self)
    }
}

/// How many times `name` appears as a name in `expr`, and the depth of the
/// deepest one (the root is depth 1). Counts a name a `let` hides too, so it
/// may be more than [`substitute`] replaces, never fewer.
fn uses(expr: &SpecExpr, name: &str, depth: usize) -> (usize, usize) {
    let own = matches!(expr, SpecExpr::Ident(ident) if ident == name);
    expr.children().fold(
        (usize::from(own), if own { depth } else { 0 }),
        |(count, deepest), child| {
            let (n, d) = uses(child, name, depth + 1);
            (count.saturating_add(n), deepest.max(d))
        },
    )
}

/// The size of `body` with each parameter replaced by its argument: what
/// [`substitute`] builds, which keeps the tree's shape and swaps leaves.
fn inlined_size(body: &SpecExpr, params: &[String], args: &[(SpecExpr, Size)]) -> Size {
    let mut size = Size::of(body);
    size.inlined = true;
    for (param, (_, arg)) in params.iter().zip(args) {
        // A use at depth `d` becomes the argument's root: the argument's
        // deepest node then sits at `d - 1 + arg.height`.
        let (count, deepest) = uses(body, param, 1);
        if count > 0 {
            size.nodes = size
                .nodes
                .saturating_add(count.saturating_mul(arg.nodes - 1));
            size.height = size.height.max(deepest - 1 + arg.height);
        }
    }
    size
}

fn expand_measured(
    expr: &SpecExpr,
    scope: &HashMap<String, ContractKey>,
    definitions: &HashMap<ContractKey, Definition>,
    scopes: &HashMap<PathBuf, HashMap<String, ContractKey>>,
    cache: &mut HashMap<ContractKey, Arc<Contract>>,
    stack: &mut Vec<ContractKey>,
) -> Result<(SpecExpr, Size), String> {
    match expr {
        SpecExpr::Call(name, args) => {
            let Some(target) = scope.get(name) else {
                return Err(format!("unknown imported contract: {name}"));
            };
            let Some(definition) = definitions.get(target) else {
                return Err(format!("contract not found: {name}"));
            };
            if definition.contract.kind == axiom_parser::DeclarationKind::Extern {
                return Err(format!(
                    "effect {name} cannot be used in a rule; call it from a page's `when` line (`x = {name}(...)`)"
                ));
            }
            if definition.contract.params.len() != args.len() {
                return Err(format!(
                    "contract {name} expects {} arguments, got {}",
                    definition.contract.params.len(),
                    args.len()
                ));
            }
            // Stop as soon as the arguments alone are too large, before
            // building the rest of them.
            let mut total = Size {
                nodes: 1,
                height: 1,
                inlined: true,
            };
            let args = args
                .iter()
                .map(|arg| {
                    let (arg, size) =
                        expand_measured(arg, scope, definitions, scopes, cache, stack)?;
                    total.nodes = total.nodes.saturating_add(size.nodes);
                    total.check(name)?;
                    Ok((arg, size))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let callee = expand_contract(target, definitions, scopes, cache, stack)?;
            let body = result_body(&callee)?;
            let params = callee
                .params
                .iter()
                .map(|param| param.name.clone())
                .collect::<Vec<_>>();
            let size = inlined_size(body, &params, &args).check(name)?;
            let substitutions = params
                .into_iter()
                .zip(args.into_iter().map(|(arg, _)| arg))
                .collect::<HashMap<_, _>>();
            Ok((substitute(body, &substitutions), size))
        }
        _ => {
            let mut size = Size {
                nodes: 1,
                height: 1,
                inlined: false,
            };
            let owner = stack
                .last()
                .map_or("a rule", |key| key.1.as_str())
                .to_string();
            let expanded = expr.try_map_children(|child| {
                let (child, child_size) =
                    expand_measured(child, scope, definitions, scopes, cache, stack)?;
                size.nodes = size.nodes.saturating_add(child_size.nodes);
                size.height = size.height.max(child_size.height + 1);
                size.inlined |= child_size.inlined;
                size.check(&owner)?;
                Ok::<_, String>(child)
            })?;
            Ok((expanded, size))
        }
    }
}

fn result_body(contract: &Contract) -> Result<&SpecExpr, String> {
    // Further ensures (`promise` lines) are proven for the callee itself and
    // follow from this body, so inlining only the body is exact.
    let is_result = |e: &SpecExpr| {
        matches!(e, SpecExpr::Binary(axiom_parser::BinaryOp::Eq, lhs, _)
            if matches!(lhs.as_ref(), SpecExpr::Ident(name) if name == "result"))
    };
    let first = match contract.ensures.as_slice() {
        [only] => only,
        [first, ..] if is_result(first) => first,
        _ => {
            return Err(format!(
                "contract {} must have exactly one ensures equality when called",
                contract.name
            ));
        }
    };
    let SpecExpr::Binary(axiom_parser::BinaryOp::Eq, lhs, rhs) = first else {
        return Err(format!(
            "contract {} must return a result equality when called",
            contract.name
        ));
    };
    if matches!(lhs.as_ref(), SpecExpr::Ident(name) if name == "result") {
        Ok(rhs)
    } else if matches!(rhs.as_ref(), SpecExpr::Ident(name) if name == "result") {
        Ok(lhs)
    } else {
        Err(format!(
            "contract {} must compare result when called",
            contract.name
        ))
    }
}

/// Replaces the parameters in `values` inside a callee body, without
/// capture: a `let` or `for` name hides the parameter it shares a name with,
/// and one that would capture a name in an argument is renamed first.
fn substitute(expr: &SpecExpr, values: &HashMap<String, SpecExpr>) -> SpecExpr {
    match expr {
        SpecExpr::Ident(name) => values
            .get(name)
            .cloned()
            .unwrap_or_else(|| SpecExpr::Ident(name.clone())),
        SpecExpr::Let(name, value, body) => {
            let value = substitute(value, values);
            let (names, nested) = bind(&[name], body, values);
            SpecExpr::Let(
                names[0].clone(),
                Box::new(value),
                Box::new(substitute(body, &nested)),
            )
        }
        SpecExpr::For {
            index,
            start,
            end,
            accumulator,
            initial,
            invariant,
            body,
        } => {
            let initial = substitute(initial, values);
            let scope = SpecExpr::List(vec![invariant.as_ref().clone(), body.as_ref().clone()]);
            let (names, nested) = bind(&[index, accumulator], &scope, values);
            SpecExpr::For {
                index: names[0].clone(),
                start: *start,
                end: *end,
                accumulator: names[1].clone(),
                initial: Box::new(initial),
                invariant: Box::new(substitute(invariant, &nested)),
                body: Box::new(substitute(body, &nested)),
            }
        }
        _ => expr.map_children(|child| substitute(child, values)),
    }
}

/// The names `binders` take inside `scope`, and the substitutions to apply
/// there. A binder hides the parameter of the same name; a binder that
/// would capture a name used by a substituted argument gets a fresh name.
fn bind(
    binders: &[&String],
    scope: &SpecExpr,
    values: &HashMap<String, SpecExpr>,
) -> (Vec<String>, HashMap<String, SpecExpr>) {
    let mut nested = values.clone();
    for binder in binders {
        nested.remove(*binder);
    }
    let mut taken = HashSet::new();
    for value in nested.values() {
        collect_names(value, &mut taken);
    }
    if binders.iter().all(|binder| !taken.contains(*binder)) {
        return (
            binders.iter().map(|binder| (*binder).clone()).collect(),
            nested,
        );
    }
    // Only parameters the scope reads can be captured; drop the rest so an
    // argument for an unused parameter does not force a rename.
    let mut in_scope = HashSet::new();
    collect_names(scope, &mut in_scope);
    nested.retain(|name, _| in_scope.contains(name));
    let mut taken = in_scope;
    for value in nested.values() {
        collect_names(value, &mut taken);
    }
    taken.extend(binders.iter().map(|binder| (*binder).clone()));
    let mut names = Vec::with_capacity(binders.len());
    for binder in binders {
        let captures = nested.values().any(|value| mentions_name(value, binder));
        if !captures {
            names.push((*binder).clone());
            continue;
        }
        let fresh = (1..)
            .map(|n| format!("{binder}_{n}"))
            .find(|candidate| !taken.contains(candidate))
            .expect("an unused name exists");
        taken.insert(fresh.clone());
        nested.insert((*binder).clone(), SpecExpr::Ident(fresh.clone()));
        names.push(fresh);
    }
    (names, nested)
}

/// Every identifier, binder and called name in `expr`.
fn collect_names(expr: &SpecExpr, names: &mut HashSet<String>) {
    match expr {
        SpecExpr::Ident(name) | SpecExpr::Let(name, _, _) | SpecExpr::Call(name, _) => {
            names.insert(name.clone());
        }
        SpecExpr::For {
            index, accumulator, ..
        } => {
            names.insert(index.clone());
            names.insert(accumulator.clone());
        }
        _ => {}
    }
    for child in expr.children() {
        collect_names(child, names);
    }
}

fn mentions_name(expr: &SpecExpr, name: &str) -> bool {
    matches!(expr, SpecExpr::Ident(ident) if ident == name)
        || expr.children().any(|child| mentions_name(child, name))
}

fn expand_components(
    page: &mut Page,
    components: &HashMap<String, Component>,
    source: &Path,
) -> Result<(), String> {
    page.elements = expand_elements(&page.elements, components, &mut Vec::new(), source, &mut 0)?;
    Ok(())
}

/// The most elements a page may have once its components are written out.
/// A component that uses another twice doubles at each level.
const MAX_PAGE_ELEMENTS: usize = 10_000;

/// Writes out each `use` of a component. `made` counts the elements written
/// so far, so the work stops at [`MAX_PAGE_ELEMENTS`] instead of after it.
fn expand_elements(
    elements: &[PageElement],
    components: &HashMap<String, Component>,
    stack: &mut Vec<String>,
    source: &Path,
    made: &mut usize,
) -> Result<Vec<PageElement>, String> {
    let mut expanded = Vec::new();
    for element in elements {
        *made += 1;
        if *made > MAX_PAGE_ELEMENTS {
            return Err(format!(
                "{}: the page is too large once its components are written out (more than {MAX_PAGE_ELEMENTS} parts); use each component fewer times",
                source.display()
            ));
        }
        match element {
            PageElement::Use { name } => {
                if stack.contains(name) {
                    return Err(format!(
                        "{}: circular component use: {}",
                        source.display(),
                        name
                    ));
                }
                if stack.len() >= MAX_CALL_CHAIN {
                    return Err(format!(
                        "{}: more than {MAX_CALL_CHAIN} components use one another in a chain; shorten the chain",
                        source.display()
                    ));
                }
                let component = components
                    .get(name)
                    .ok_or_else(|| format!("{}: unknown component: {name}", source.display()))?;
                stack.push(name.clone());
                expanded.extend(expand_elements(
                    &component.elements,
                    components,
                    stack,
                    source,
                    made,
                )?);
                stack.pop();
            }
            PageElement::List {
                state,
                item,
                elements,
            } => expanded.push(PageElement::List {
                state: state.clone(),
                item: item.clone(),
                elements: expand_elements(elements, components, stack, source, made)?,
            }),
            other => expanded.push(other.clone()),
        }
    }
    Ok(expanded)
}

fn validate_page(
    page: &Page,
    source: &Path,
    scope: Option<&HashMap<String, ContractKey>>,
    definitions: &HashMap<ContractKey, Definition>,
    records: &HashMap<String, RecordDef>,
) -> Result<Vec<(String, axiom_parser::ChoiceType)>, String> {
    let mut states = HashMap::new();
    for state in &page.states {
        if matches!(state.ty, Type::FixedArray(_, _)) {
            return Err(format!(
                "{}: verified fixed arrays cannot be used as application state",
                source.display()
            ));
        }
        if states
            .insert(state.name.clone(), state.ty.clone())
            .is_some()
        {
            return Err(format!(
                "{}: duplicate page state: {}",
                source.display(),
                state.name
            ));
        }
    }
    for state in &page.states {
        let initial_type =
            page_expr_type(&state.initial, &states, records, &HashMap::new(), source)?;
        if !types_compatible_expr(&initial_type, &state.ty, &state.initial) {
            return Err(format!(
                "{}: state {} initial value has type {:?}, expected {:?}",
                source.display(),
                state.name,
                initial_type,
                state.ty
            ));
        }
    }

    for name in &page.persisted {
        if !states.contains_key(name) {
            return Err(format!(
                "{}: persist references unknown state: {name}",
                source.display()
            ));
        }
    }

    let mut reducer_names = HashSet::new();
    for reducer in &page.reducers {
        if !reducer_names.insert(reducer.name.as_str()) {
            return Err(format!(
                "{}: duplicate reducer: {}",
                source.display(),
                reducer.name
            ));
        }
        for update in &reducer.updates {
            if let Some(rows) = table_update(update) {
                let state_type =
                    path_type(&update.state, &states, records, &HashMap::new(), source)?;
                let Type::List(item) = state_type else {
                    return Err(format!(
                        "{}: {} is not a table",
                        source.display(),
                        update.state
                    ));
                };
                if let Some(row) = rows {
                    let row_type = page_expr_type(row, &states, records, &HashMap::new(), source)?;
                    if !types_compatible(&row_type, &item) {
                        return Err(format!(
                            "{}: row does not match table {}",
                            source.display(),
                            update.state
                        ));
                    }
                }
                continue;
            }
            validate_call(
                &update.state,
                &update.function,
                &update.args,
                &states,
                records,
                &HashMap::new(),
                scope,
                definitions,
                source,
            )?;
        }
    }

    validate_elements(
        &page.elements,
        &states,
        records,
        &HashMap::new(),
        scope,
        definitions,
        &page.reducers,
        source,
    )?;
    validate_decimals(page, scope, definitions, source)?;
    text_choices(page, &states, scope, definitions, source)
}

/// The page calls (buttons and reducer updates, in lists too) in order.
fn page_calls<'a>(elements: &'a [PageElement], out: &mut Vec<(&'a str, &'a [SpecExpr])>) {
    for element in elements {
        match element {
            PageElement::Button { function, args, .. } => out.push((function, args)),
            PageElement::List { elements, .. } => page_calls(elements, out),
            _ => {}
        }
    }
}

/// Text states that a rule takes as a type: the page shows the type's
/// values for them. A state gives one type.
fn text_choices(
    page: &Page,
    states: &HashMap<String, Type>,
    scope: Option<&HashMap<String, ContractKey>>,
    definitions: &HashMap<ContractKey, Definition>,
    source: &Path,
) -> Result<Vec<(String, axiom_parser::ChoiceType)>, String> {
    let mut calls = Vec::new();
    page_calls(&page.elements, &mut calls);
    for reducer in &page.reducers {
        for update in &reducer.updates {
            if table_update(update).is_none() {
                calls.push((&update.function, &update.args));
            }
        }
    }
    let mut out: Vec<(String, axiom_parser::ChoiceType)> = Vec::new();
    for (function, args) in calls {
        let Some(definition) = scope
            .and_then(|scope| scope.get(function))
            .and_then(|key| definitions.get(key))
        else {
            continue;
        };
        for (index, arg) in args.iter().enumerate() {
            let SpecExpr::Ident(name) = arg else { continue };
            if states.get(name) != Some(&Type::Text) {
                continue;
            }
            let Some(param) = definition.contract.params.get(index) else {
                continue;
            };
            let Some((_, choice)) = definition
                .contract
                .choices
                .iter()
                .find(|(n, _)| n == &param.name)
            else {
                continue;
            };
            match out.iter().find(|(state, _)| state == name) {
                Some((_, other)) if other.name != choice.name => {
                    return Err(format!(
                        "{}: text state {name} is passed to {} and {}; give it one type",
                        source.display(),
                        other.name,
                        choice.name
                    ));
                }
                Some(_) => {}
                None => out.push((name.clone(), choice.clone())),
            }
        }
    }
    Ok(out)
}

/// Values with decimals are stored times 10^places, so a button passes them
/// only to rules with the same places.
fn validate_decimals(
    page: &Page,
    scope: Option<&HashMap<String, ContractKey>>,
    definitions: &HashMap<ContractKey, Definition>,
    source: &Path,
) -> Result<(), String> {
    let places: HashMap<&str, u32> = page
        .states
        .iter()
        .map(|state| (state.name.as_str(), state.decimals))
        .collect();
    let of_state = |name: &str| places.get(name).copied().unwrap_or(0);
    let uses_decimals = |expr: &SpecExpr| {
        fn walk(expr: &SpecExpr, of_state: &dyn Fn(&str) -> u32) -> bool {
            match expr {
                SpecExpr::Ident(name) => of_state(name) > 0,
                SpecExpr::Binary(_, left, right) => walk(left, of_state) || walk(right, of_state),
                SpecExpr::If(condition, then, otherwise) => {
                    walk(condition, of_state) || walk(then, of_state) || walk(otherwise, of_state)
                }
                SpecExpr::Call(_, args) => args.iter().any(|arg| walk(arg, of_state)),
                _ => false,
            }
        }
        walk(expr, &of_state)
    };
    let check_call = |state: &str, function: &str, args: &[SpecExpr]| -> Result<(), String> {
        if scope
            .and_then(|scope| scope.get(function))
            .and_then(|key| definitions.get(key))
            .is_some_and(|definition| definition.contract.wide)
        {
            // shortcut: pages run 32-bit WebAssembly; allow once i64 lowering lands (#159).
            return Err(format!(
                "{}: {function} uses big numbers, which pages cannot use yet; call it from TS or Rust",
                source.display()
            ));
        }
        let rule_places = scope
            .and_then(|scope| scope.get(function))
            .and_then(|key| definitions.get(key))
            .map_or(0, |definition| definition.contract.decimals);
        let mismatch = |what: &str, found: u32| {
            format!(
                "{}: {what} has {found} decimal places but {function} has {rule_places}; use the same `with N decimals`",
                source.display()
            )
        };
        if of_state(state) != rule_places {
            return Err(mismatch(state, of_state(state)));
        }
        for arg in args {
            match arg {
                SpecExpr::Ident(name) if of_state(name) != rule_places => {
                    return Err(mismatch(name, of_state(name)));
                }
                SpecExpr::Ident(_) => {}
                _ if rule_places > 0 => {
                    return Err(format!(
                        "{}: {function} has decimals; pass saved values by name",
                        source.display()
                    ));
                }
                other if uses_decimals(other) => {
                    return Err(format!(
                        "{}: {function} has no decimals but gets a value with decimals",
                        source.display()
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    };
    // Buttons and `when ... is clicked` blocks (reducers) call rules alike.
    for element in &page.elements {
        if let PageElement::Button {
            state,
            function,
            args,
            ..
        } = element
        {
            check_call(state, function, args)?;
        }
    }
    for update in page.reducers.iter().flat_map(|reducer| &reducer.updates) {
        if table_update(update).is_none() {
            check_call(&update.state, &update.function, &update.args)?;
        }
    }
    Ok(())
}

fn page_expr_type(
    expr: &SpecExpr,
    states: &HashMap<String, axiom_parser::Type>,
    records: &HashMap<String, RecordDef>,
    locals: &HashMap<String, Type>,
    source: &Path,
) -> Result<axiom_parser::Type, String> {
    match expr {
        SpecExpr::Ident(name) => locals
            .get(name)
            .or_else(|| states.get(name))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "{}: page expression references unknown state: {name}",
                    source.display()
                )
            }),
        SpecExpr::Number(_) => Ok(Type::U32),
        SpecExpr::Bool(_) => Ok(Type::Bool),
        SpecExpr::Text(_) => Ok(Type::Text),
        SpecExpr::List(values) => {
            let Some(first) = values.first() else {
                return Ok(Type::List(Box::new(Type::Unknown)));
            };
            let item = page_expr_type(first, states, records, locals, source)?;
            for value in &values[1..] {
                let value_type = page_expr_type(value, states, records, locals, source)?;
                if !types_compatible(&value_type, &item) {
                    return Err(format!(
                        "{}: list values have incompatible types",
                        source.display()
                    ));
                }
            }
            Ok(Type::List(Box::new(item)))
        }
        SpecExpr::Record { name, fields } => {
            let definition = records
                .get(name)
                .ok_or_else(|| format!("{}: unknown record: {name}", source.display()))?;
            if fields.len() != definition.fields.len() {
                return Err(format!(
                    "{}: record {} expects {} fields, got {}",
                    source.display(),
                    name,
                    definition.fields.len(),
                    fields.len()
                ));
            }
            for field in &definition.fields {
                let Some((_, value)) = fields.iter().find(|(name, _)| name == &field.name) else {
                    return Err(format!(
                        "{}: record {} is missing field {}",
                        source.display(),
                        name,
                        field.name
                    ));
                };
                let actual = page_expr_type(value, states, records, locals, source)?;
                if !types_compatible(&actual, &field.ty) {
                    return Err(format!(
                        "{}: field {} has type {:?}, expected {:?}",
                        source.display(),
                        field.name,
                        actual,
                        field.ty
                    ));
                }
            }
            Ok(Type::Record(name.clone()))
        }
        SpecExpr::Field(value, field) => {
            let Type::Record(record_name) = page_expr_type(value, states, records, locals, source)?
            else {
                return Err(format!("{}: only records have fields", source.display()));
            };
            let definition = records
                .get(&record_name)
                .ok_or_else(|| format!("{}: unknown record: {record_name}", source.display()))?;
            definition
                .fields
                .iter()
                .find(|candidate| candidate.name == *field)
                .map(|candidate| candidate.ty.clone())
                .ok_or_else(|| {
                    format!(
                        "{}: unknown field {}.{}",
                        source.display(),
                        record_name,
                        field
                    )
                })
        }
        SpecExpr::Index(_, _) | SpecExpr::ArrayUpdate(_, _, _) => Err(format!(
            "{}: verified fixed arrays cannot be used in application expressions",
            source.display()
        )),
        SpecExpr::For { .. } => Err(format!(
            "{}: bounded verified loops cannot be used in application expressions",
            source.display()
        )),
        SpecExpr::Let(name, value, body) => {
            let value_type = page_expr_type(value, states, records, locals, source)?;
            let mut nested = locals.clone();
            nested.insert(name.clone(), value_type);
            page_expr_type(body, states, records, &nested, source)
        }
        SpecExpr::If(condition, then_branch, else_branch) => {
            if page_expr_type(condition, states, records, locals, source)? != Type::Bool {
                return Err(format!(
                    "{}: if condition must be boolean",
                    source.display()
                ));
            }
            let then_type = page_expr_type(then_branch, states, records, locals, source)?;
            let else_type = page_expr_type(else_branch, states, records, locals, source)?;
            if !types_compatible(&then_type, &else_type) {
                return Err(format!(
                    "{}: if branches must have the same type",
                    source.display()
                ));
            }
            Ok(then_type)
        }
        SpecExpr::Binary(op, lhs, rhs) => {
            let lhs_type = page_expr_type(lhs, states, records, locals, source)?;
            let rhs_type = page_expr_type(rhs, states, records, locals, source)?;
            match op {
                axiom_parser::BinaryOp::Eq | axiom_parser::BinaryOp::Ne
                    if types_compatible(&lhs_type, &rhs_type)
                        || page_numeric_type(lhs, &lhs_type, rhs, &rhs_type).is_some() =>
                {
                    Ok(Type::Bool)
                }
                axiom_parser::BinaryOp::And | axiom_parser::BinaryOp::Or
                    if lhs_type == Type::Bool && rhs_type == Type::Bool =>
                {
                    Ok(Type::Bool)
                }
                axiom_parser::BinaryOp::AddWrap
                | axiom_parser::BinaryOp::SubWrap
                | axiom_parser::BinaryOp::SubChecked
                | axiom_parser::BinaryOp::MulWrap
                | axiom_parser::BinaryOp::Div
                | axiom_parser::BinaryOp::Rem
                | axiom_parser::BinaryOp::Shl
                | axiom_parser::BinaryOp::BitAnd
                | axiom_parser::BinaryOp::BitOr
                | axiom_parser::BinaryOp::BitXor
                    if let Some(ty) = page_numeric_type(lhs, &lhs_type, rhs, &rhs_type) =>
                {
                    Ok(ty)
                }
                axiom_parser::BinaryOp::Lt
                | axiom_parser::BinaryOp::Le
                | axiom_parser::BinaryOp::Gt
                | axiom_parser::BinaryOp::Ge
                    if page_numeric_type(lhs, &lhs_type, rhs, &rhs_type).is_some() =>
                {
                    Ok(Type::Bool)
                }
                _ => Err(format!(
                    "{}: invalid page expression types",
                    source.display()
                )),
            }
        }
        SpecExpr::Call(name, _) => Err(format!(
            "{}: page expressions cannot call {name}; set a value with `x = {name}(...)` on a `when` line",
            source.display()
        )),
    }
}

fn page_numeric_type(
    lhs: &SpecExpr,
    lhs_type: &Type,
    rhs: &SpecExpr,
    rhs_type: &Type,
) -> Option<Type> {
    match (lhs_type, rhs_type) {
        (Type::U32, Type::U32) => Some(Type::U32),
        (Type::I32, Type::I32) => Some(Type::I32),
        (Type::I32, Type::U32) if axiom_parser::is_literal(rhs) => Some(Type::I32),
        (Type::U32, Type::I32) if axiom_parser::is_literal(lhs) => Some(Type::I32),
        _ => None,
    }
}

fn types_compatible(actual: &Type, expected: &Type) -> bool {
    if actual == &Type::Unknown || expected == &Type::Unknown {
        return true;
    }
    match (actual, expected) {
        (Type::List(actual), Type::List(expected)) => types_compatible(actual, expected),
        (Type::FixedArray(_, _), _) | (_, Type::FixedArray(_, _)) => actual == expected,
        _ => actual == expected,
    }
}

fn types_compatible_expr(actual: &Type, expected: &Type, expr: &SpecExpr) -> bool {
    types_compatible(actual, expected)
        || (expected == &Type::I32 && actual == &Type::U32 && matches!(expr, SpecExpr::Number(_)))
}

fn path_type(
    path: &str,
    states: &HashMap<String, Type>,
    records: &HashMap<String, RecordDef>,
    locals: &HashMap<String, Type>,
    source: &Path,
) -> Result<Type, String> {
    let mut parts = path.split('.');
    let root = parts.next().unwrap_or_default();
    let mut current = locals
        .get(root)
        .or_else(|| states.get(root))
        .cloned()
        .ok_or_else(|| format!("{}: unknown state or item: {root}", source.display()))?;
    for field in parts {
        let Type::Record(record_name) = current else {
            return Err(format!(
                "{}: {} has no field {}",
                source.display(),
                root,
                field
            ));
        };
        let definition = records
            .get(&record_name)
            .ok_or_else(|| format!("{}: unknown record: {record_name}", source.display()))?;
        current = definition
            .fields
            .iter()
            .find(|candidate| candidate.name == field)
            .map(|candidate| candidate.ty.clone())
            .ok_or_else(|| {
                format!(
                    "{}: unknown field {}.{}",
                    source.display(),
                    record_name,
                    field
                )
            })?;
    }
    Ok(current)
}

/// `__append(row)` and `__empty()` add a row to or empty a table (a list
/// state); they are page bookkeeping, not rules. Returns the row, if any.
fn table_update(update: &axiom_parser::ReducerUpdate) -> Option<Option<&SpecExpr>> {
    match (update.function.as_str(), update.args.as_slice()) {
        ("__append", [row]) => Some(Some(row)),
        ("__empty", []) => Some(None),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_call(
    state: &str,
    function: &str,
    args: &[SpecExpr],
    states: &HashMap<String, Type>,
    records: &HashMap<String, RecordDef>,
    locals: &HashMap<String, Type>,
    scope: Option<&HashMap<String, ContractKey>>,
    definitions: &HashMap<ContractKey, Definition>,
    source: &Path,
) -> Result<(), String> {
    let state_type = path_type(state, states, records, locals, source)?;
    let Some(scope) = scope else {
        return Err(format!("{}: missing module scope", source.display()));
    };
    let Some(key) = scope.get(function) else {
        return Err(format!(
            "{}: page calls unknown contract: {function}",
            source.display()
        ));
    };
    let definition = definitions
        .get(key)
        .ok_or_else(|| format!("{}: contract not found: {function}", source.display()))?;
    if definition.contract.params.len() != args.len() {
        return Err(format!(
            "{}: page call {} expects {} arguments, got {}",
            source.display(),
            function,
            definition.contract.params.len(),
            args.len()
        ));
    }
    // A rule with text answers returns a position the runtime turns into text.
    let return_type = if definition.contract.labels.is_empty() {
        definition.contract.return_type.clone()
    } else {
        Type::Text
    };
    if !types_compatible(&return_type, &state_type) {
        return Err(format!(
            "{}: target {} and contract {} have different types",
            source.display(),
            state,
            function
        ));
    }
    for (index, arg) in args.iter().enumerate() {
        let actual_type = page_expr_type(arg, states, records, locals, source)?;
        let expected_type = &definition.contract.params[index].ty;
        // A whole number may go into a `can be negative` rule; the runtime
        // rejects values above i32::MAX before the call.
        let widens = actual_type == Type::U32 && expected_type == &Type::I32;
        // Text goes into a type's input; the runtime turns it into the place.
        let text_choice = actual_type == Type::Text
            && definition
                .contract
                .choices
                .iter()
                .any(|(n, _)| n == &definition.contract.params[index].name);
        if !widens && !text_choice && !types_compatible_expr(&actual_type, expected_type, arg) {
            return Err(format!(
                "{}: argument {} of {} has type {:?}, expected {:?}",
                source.display(),
                index + 1,
                function,
                actual_type,
                expected_type
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_elements(
    elements: &[PageElement],
    states: &HashMap<String, Type>,
    records: &HashMap<String, RecordDef>,
    locals: &HashMap<String, Type>,
    scope: Option<&HashMap<String, ContractKey>>,
    definitions: &HashMap<ContractKey, Definition>,
    reducers: &[Reducer],
    source: &Path,
) -> Result<(), String> {
    for element in elements {
        match element {
            PageElement::Show { state } => {
                path_type(state, states, records, locals, source)?;
            }
            PageElement::ShowExpr { value } => {
                page_expr_type(value, states, records, locals, source)?;
            }
            PageElement::ShowText { .. } => {}
            PageElement::Transfers { sends, names } => {
                for state in sends.iter().chain(names) {
                    path_type(state, states, records, locals, source)?;
                }
            }
            PageElement::WhenShow { condition, .. } => {
                if page_expr_type(condition, states, records, locals, source)? != Type::Bool {
                    return Err(format!(
                        "{}: conditional show requires a bool expression",
                        source.display()
                    ));
                }
            }
            PageElement::Input { state, .. } => {
                if state.contains('.') {
                    return Err(format!(
                        "{}: input requires a top-level state: {state}",
                        source.display(),
                    ));
                }
                let input_type = path_type(state, states, records, locals, source)?;
                if !matches!(input_type, Type::Text | Type::U32 | Type::I32 | Type::Bool) {
                    return Err(format!(
                        "{}: input state must be text or a scalar: {state}",
                        source.display(),
                    ));
                }
            }
            PageElement::Button {
                state,
                function,
                args,
                ..
            } => {
                validate_call(
                    state,
                    function,
                    args,
                    states,
                    records,
                    locals,
                    scope,
                    definitions,
                    source,
                )?;
            }
            PageElement::RunReducer { reducer, .. } => {
                if !reducers.iter().any(|candidate| candidate.name == *reducer) {
                    return Err(format!("{}: unknown reducer: {reducer}", source.display()));
                }
            }
            PageElement::Add { state, value, .. } => {
                let Type::List(item_type) = path_type(state, states, records, locals, source)?
                else {
                    return Err(format!(
                        "{}: adds target must be a list: {state}",
                        source.display()
                    ));
                };
                let value_type = page_expr_type(value, states, records, locals, source)?;
                if !types_compatible(&value_type, &item_type) {
                    return Err(format!(
                        "{}: list item has type {:?}, expected {:?}",
                        source.display(),
                        value_type,
                        item_type
                    ));
                }
            }
            PageElement::List {
                state,
                item,
                elements,
            } => {
                let Type::List(item_type) = path_type(state, states, records, locals, source)?
                else {
                    return Err(format!(
                        "{}: list element needs a list state: {state}",
                        source.display()
                    ));
                };
                let mut nested = locals.clone();
                nested.insert(item.clone(), *item_type);
                validate_elements(
                    elements,
                    states,
                    records,
                    &nested,
                    scope,
                    definitions,
                    reducers,
                    source,
                )?;
            }
            PageElement::Use { name } => {
                return Err(format!(
                    "{}: unresolved component: {name}",
                    source.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn ident(name: &str) -> SpecExpr {
        SpecExpr::Ident(name.to_string())
    }

    #[test]
    fn substitution_renames_loop_names_that_would_capture_an_argument() {
        // for i in 0..3 with acc = a { acc +% i }, called with a := i +% acc
        let body = SpecExpr::For {
            index: "i".into(),
            start: 0,
            end: 3,
            accumulator: "acc".into(),
            initial: Box::new(ident("a")),
            invariant: Box::new(SpecExpr::Bool(true)),
            body: Box::new(SpecExpr::Binary(
                axiom_parser::BinaryOp::AddWrap,
                Box::new(ident("acc")),
                Box::new(SpecExpr::Binary(
                    axiom_parser::BinaryOp::AddWrap,
                    Box::new(ident("i")),
                    Box::new(ident("a")),
                )),
            )),
        };
        let argument = SpecExpr::Binary(
            axiom_parser::BinaryOp::AddWrap,
            Box::new(ident("i")),
            Box::new(ident("acc")),
        );
        let values = HashMap::from([("a".to_string(), argument.clone())]);
        let SpecExpr::For {
            index,
            accumulator,
            initial,
            body,
            ..
        } = substitute(&body, &values)
        else {
            panic!("expected a loop");
        };
        assert_eq!((index.as_str(), accumulator.as_str()), ("i_1", "acc_1"));
        assert_eq!(*initial, argument);
        assert_eq!(
            *body,
            SpecExpr::Binary(
                axiom_parser::BinaryOp::AddWrap,
                Box::new(ident("acc_1")),
                Box::new(SpecExpr::Binary(
                    axiom_parser::BinaryOp::AddWrap,
                    Box::new(ident("i_1")),
                    Box::new(argument),
                )),
            )
        );
    }

    #[test]
    fn substitution_keeps_names_that_capture_nothing() {
        let body = SpecExpr::Let(
            "t".into(),
            Box::new(SpecExpr::Number(2)),
            Box::new(SpecExpr::Binary(
                axiom_parser::BinaryOp::AddWrap,
                Box::new(ident("a")),
                Box::new(ident("t")),
            )),
        );
        // `b` is not read inside the `let`, so its argument `t` cannot be captured.
        let values = HashMap::from([("a".to_string(), ident("x")), ("b".to_string(), ident("t"))]);
        assert_eq!(
            substitute(&body, &values),
            SpecExpr::Let(
                "t".into(),
                Box::new(SpecExpr::Number(2)),
                Box::new(SpecExpr::Binary(
                    axiom_parser::BinaryOp::AddWrap,
                    Box::new(ident("x")),
                    Box::new(ident("t")),
                )),
            )
        );
    }

    #[test]
    fn config_comments_skip_quoted_hashes() {
        assert_eq!(
            strip_comment("entry = \"a#b.ax\" # main"),
            "entry = \"a#b.ax\" "
        );
        assert_eq!(strip_comment("entry = 'c#.ax'"), "entry = 'c#.ax'");
        assert_eq!(strip_comment("entry = main.ax # note"), "entry = main.ax ");
        assert_eq!(strip_comment("# only a comment"), "");
    }

    fn assert_same_project(left: &Project, right: &Project) {
        assert_eq!(left.config, right.config);
        assert_eq!(left.files, right.files);
        assert_eq!(left.verification_order, right.verification_order);
        assert_eq!(left.verification_callee_ids, right.verification_callee_ids);
        assert_eq!(left.verification_callees, right.verification_callees);
        assert_eq!(
            left.contracts
                .iter()
                .map(|linked| (&linked.source, &linked.contract))
                .collect::<Vec<_>>(),
            right
                .contracts
                .iter()
                .map(|linked| (&linked.source, &linked.contract))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            left.verification_summaries
                .iter()
                .map(|linked| (&linked.source, &linked.contract))
                .collect::<Vec<_>>(),
            right
                .verification_summaries
                .iter()
                .map(|linked| (&linked.source, &linked.contract))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            left.pages
                .iter()
                .map(|page| (&page.source, &page.page))
                .collect::<Vec<_>>(),
            right
                .pages
                .iter()
                .map(|page| (&page.source, &page.page))
                .collect::<Vec<_>>()
        );
        let source_bytes = |project: &Project| {
            let mut values = project
                .source_contents
                .iter()
                .map(|(path, bytes)| (path.clone(), bytes.to_vec()))
                .collect::<Vec<_>>();
            values.sort_by(|left, right| left.0.cmp(&right.0));
            values
        };
        assert_eq!(source_bytes(left), source_bytes(right));
    }

    #[test]
    fn retained_loader_matches_cold_load_across_edit_classes_and_recovery() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-retained-loader-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("leaf.ax"),
            "export contract leaf(value: u32) -> u32 { requires value > 0; ensures result == value; }",
        )
        .unwrap();
        fs::write(
            root.join("middle.ax"),
            "import { leaf } from \"./leaf.ax\";\nexport contract middle(value: u32) -> u32 { requires value > 0; ensures result == leaf(value); }",
        )
        .unwrap();
        fs::write(
            root.join("unrelated.ax"),
            "export contract unrelated(value: u32) -> u32 { ensures result == value; }",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { middle } from \"./middle.ax\";\nimport { unrelated } from \"./unrelated.ax\";\ncontract root(value: u32) -> u32 { requires value > 0; ensures result == middle(value); }",
        )
        .unwrap();
        let config = root.join("synthetix.toml");
        fs::write(
            &config,
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let mut loader = RetainedProjectLoader::default();
        let (first, first_stats) = loader.load(&config).unwrap();
        assert_same_project(&first, &load(&config).unwrap());
        assert_eq!(first_stats.modules_parsed, 4);
        assert_eq!(first_stats.contracts_relinked, 4);
        let (noop, noop_stats) = loader.load(&config).unwrap();
        assert_same_project(&noop, &load(&config).unwrap());
        assert_eq!(noop_stats.modules_parsed, 0);
        assert_eq!(noop_stats.modules_reused, 4);
        assert_eq!(noop_stats.contracts_relinked, 0);
        assert_eq!(noop_stats.contracts_reused, 4);
        assert!(noop_stats.affected_modules.is_empty());

        fs::write(
            &config,
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\nstorage_schema_version = 2\n",
        )
        .unwrap();
        let (manifest_edit, manifest_stats) = loader.load(&config).unwrap();
        assert_same_project(&manifest_edit, &load(&config).unwrap());
        assert_eq!(manifest_stats.modules_parsed, 0);
        assert_eq!(manifest_stats.contracts_relinked, 0);
        assert_eq!(manifest_stats.contracts_reused, 4);
        assert!(manifest_stats.affected_modules.is_empty());

        let leaf_path = root.join("leaf.ax");
        let leaf_source = fs::read_to_string(&leaf_path).unwrap();
        fs::write(
            &leaf_path,
            leaf_source.replace("result == value", "result == value +% 0"),
        )
        .unwrap();
        let (leaf_edit, leaf_stats) = loader.load(&config).unwrap();
        assert_same_project(&leaf_edit, &load(&config).unwrap());
        assert_eq!(leaf_stats.modules_parsed, 1);
        assert_eq!(leaf_stats.modules_reused, 3);
        assert_eq!(leaf_stats.contracts_relinked, 3);
        assert_eq!(leaf_stats.contracts_reused, 1);

        let entry_path = root.join("entry.ax");
        let entry_source = fs::read_to_string(&entry_path).unwrap();
        fs::write(
            &entry_path,
            entry_source.replace("result == middle(value)", "result == middle(value) +% 0"),
        )
        .unwrap();
        let (root_edit, root_stats) = loader.load(&config).unwrap();
        assert_same_project(&root_edit, &load(&config).unwrap());
        assert_eq!(root_stats.modules_parsed, 1);
        assert_eq!(root_stats.modules_reused, 3);
        assert_eq!(root_stats.contracts_relinked, 1);
        assert_eq!(root_stats.contracts_reused, 3);

        let entry_source = fs::read_to_string(&entry_path).unwrap();
        fs::write(
            &entry_path,
            entry_source
                .lines()
                .filter(|line| !line.contains("unrelated"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let (import_edit, import_stats) = loader.load(&config).unwrap();
        assert_same_project(&import_edit, &load(&config).unwrap());
        assert_eq!(import_stats.modules_parsed, 1);
        assert_eq!(import_stats.modules_reused, 2);
        assert_eq!(import_stats.contracts_relinked, 1);
        assert_eq!(import_stats.contracts_reused, 2);
        assert_eq!(import_edit.files.len(), 3);
        assert!(
            !import_edit
                .files
                .contains(&canonical(&root.join("unrelated.ax")).unwrap())
        );

        let middle_path = root.join("middle.ax");
        let middle_source = fs::read_to_string(&middle_path).unwrap();
        fs::rename(&leaf_path, root.join("renamed.ax")).unwrap();
        fs::write(
            &middle_path,
            middle_source.replace("./leaf.ax", "./renamed.ax"),
        )
        .unwrap();
        let (renamed, rename_stats) = loader.load(&config).unwrap();
        assert_same_project(&renamed, &load(&config).unwrap());
        assert_eq!(rename_stats.modules_parsed, 2);
        assert_eq!(rename_stats.modules_reused, 1);
        assert_eq!(rename_stats.contracts_relinked, 3);
        assert_eq!(rename_stats.contracts_reused, 0);
        assert!(
            renamed
                .files
                .contains(&canonical(&root.join("renamed.ax")).unwrap())
        );
        assert!(!renamed.files.iter().any(|path| path.ends_with("leaf.ax")));

        let broken_source = middle_source.replace("./leaf.ax", "./missing.ax");
        fs::write(&middle_path, &broken_source).unwrap();
        let retained_error = loader.load(&config).unwrap_err();
        let cold_error = load(&config).unwrap_err();
        assert_eq!(retained_error, cold_error);
        fs::write(
            &middle_path,
            middle_source.replace("./leaf.ax", "./renamed.ax"),
        )
        .unwrap();
        let (recovered, recovered_stats) = loader.load(&config).unwrap();
        assert_same_project(&recovered, &load(&config).unwrap());
        assert_eq!(recovered_stats.modules_parsed, 0);
        assert_eq!(recovered_stats.modules_reused, 3);
        assert_eq!(recovered_stats.contracts_relinked, 0);
        assert_eq!(recovered_stats.contracts_reused, 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retained_loader_relinks_all_modules_when_global_records_change() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-retained-global-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("dep.ax"),
            "export contract leaf(value: u32) -> u32 { ensures result == value; }",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { leaf } from \"./dep.ax\";\ncontract root(value: u32) -> u32 { ensures result == leaf(value); }",
        )
        .unwrap();
        let config = root.join("synthetix.toml");
        fs::write(&config, "[project]\nentry = \"entry.ax\"\n").unwrap();
        let mut loader = RetainedProjectLoader::default();
        loader.load(&config).unwrap();
        fs::write(
            root.join("dep.ax"),
            "record Shared { value: u32; }\nexport contract leaf(value: u32) -> u32 { ensures result == value; }",
        )
        .unwrap();
        let (project, stats) = loader.load(&config).unwrap();
        assert_same_project(&project, &load(&config).unwrap());
        assert_eq!(stats.modules_parsed, 1);
        assert_eq!(stats.contracts_relinked, 2);
        assert_eq!(stats.contracts_reused, 0);
        assert_eq!(stats.affected_modules.len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retained_loader_follows_a_record_answer_across_files() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-retained-record-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let quote = |goods: &str| {
            format!(
                "type Bill\n  goods\n  tax\n\nquote(price, qty) -> Bill\n  need price <= 10000\n  need qty <= 100\n  goods:\n    always -> {goods}\n    promise answer <= 1000000\n  tax:\n    always -> price * qty / 10\n    promise answer <= 100000\n"
            )
        };
        fs::write(root.join("lib.ax"), quote("price * qty")).unwrap();
        fs::write(
            root.join("main.ax"),
            "from lib: quote, Bill\n\npay(price, qty)\n  need price <= 10000\n  need qty <= 100\n  always -> quote(price, qty).goods + quote(price, qty).tax\n  promise answer <= 1100000\n",
        )
        .unwrap();
        let config = root.join("synthetix.toml");
        fs::write(&config, "[project]\nentry = \"main.ax\"\n").unwrap();
        let mut loader = RetainedProjectLoader::default();
        let (project, _) = loader.load(&config).unwrap();
        assert_same_project(&project, &load(&config).unwrap());

        // The field rule changes in its own file; `pay` reads the new field.
        fs::write(root.join("lib.ax"), quote("price * qty + 1")).unwrap();
        let (project, stats) = loader.load(&config).unwrap();
        assert_same_project(&project, &load(&config).unwrap());
        assert_eq!(stats.modules_parsed, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retained_loader_reparses_a_caller_when_an_imported_rule_changes() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-retained-ranges-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("money.ax"),
            "fee(price)\n  need price <= 10000\n  always -> price\n",
        )
        .unwrap();
        fs::write(
            root.join("main.ax"),
            "from money: fee\n\nvat(p)\n  need p <= 10000\n  always -> fee(p) + p\n",
        )
        .unwrap();
        let config = root.join("synthetix.toml");
        fs::write(&config, "[project]\nentry = \"main.ax\"\n").unwrap();
        let mut loader = RetainedProjectLoader::default();
        let (project, first) = loader.load(&config).unwrap();
        assert_same_project(&project, &load(&config).unwrap());
        assert_eq!(first.modules_parsed, 2);
        let (_, noop) = loader.load(&config).unwrap();
        assert_eq!(noop.modules_parsed, 0);
        assert_eq!(noop.modules_reused, 2);

        // `fee` now answers any number: `main` must be checked again.
        fs::write(root.join("money.ax"), "fee(price)\n  always -> price\n").unwrap();
        let error = loader.load(&config).unwrap_err();
        assert!(error.contains("may go outside"), "{error}");
        assert!(load(&config).unwrap_err().contains("may go outside"));

        fs::write(
            root.join("money.ax"),
            "fee(price)\n  need price <= 10000\n  always -> price\n",
        )
        .unwrap();
        // Back to the bytes of the last good load: nothing is parsed again.
        let (project, restored) = loader.load(&config).unwrap();
        assert_same_project(&project, &load(&config).unwrap());
        assert_eq!(restored.modules_parsed, 0);
        assert_eq!(restored.modules_reused, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn links_imported_contracts_without_a_folder_convention() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("math.ax"),
            "export contract add(x: u32, y: u32) -> u32 { ensures result == x +% y; }",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { add } from \"./math.ax\"; contract total(x: u32, y: u32) -> u32 { ensures result == add(x, y); }",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        let total = project
            .contracts
            .iter()
            .find(|item| item.contract.name == "total")
            .unwrap();
        let SpecExpr::Binary(axiom_parser::BinaryOp::Eq, _, rhs) = &total.contract.ensures[0]
        else {
            panic!("expected result equality")
        };
        assert!(matches!(
            rhs.as_ref(),
            SpecExpr::Binary(axiom_parser::BinaryOp::AddWrap, _, _)
        ));
        let summary = project
            .verification_summaries
            .iter()
            .find(|item| item.contract.name == "total")
            .unwrap();
        assert!(matches!(
            &summary.contract.ensures[0],
            SpecExpr::Binary(axiom_parser::BinaryOp::Eq, _, rhs)
                if matches!(rhs.as_ref(), SpecExpr::Call(name, _) if name == "add")
        ));
        assert_eq!(project.files.len(), 2);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_circular_contract_calls_with_source_path() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-circular-call-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let entry = root.join("entry.ax");
        fs::write(
            &entry,
            "contract first(value: u32) -> u32 { ensures result == second(value); }\n\
             contract second(value: u32) -> u32 { ensures result == first(value); }",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let error = load(root.join("synthetix.toml")).unwrap_err();
        assert!(error.contains(&entry.display().to_string()));
        assert!(error.contains(&format!("{}:2:", entry.display())));
        assert!(error.contains("circular contract call: first"));
        assert!(error.contains("caller=second"));
        assert!(error.contains("callee=first"));
        assert!(error.contains("call_chain=first -> second -> first"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_missing_contract_call_with_source_location() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-missing-call-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let entry = root.join("entry.ax");
        fs::write(
            &entry,
            "contract caller(value: u32) -> u32 {\n ensures result == missing(value);\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let error = load(root.join("synthetix.toml")).unwrap_err();
        assert!(error.contains(&format!("{}:2:", entry.display())));
        assert!(error.contains("unknown contract call `missing` in `caller`"));
        assert!(!error.contains("COUNTEREXAMPLE"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verification_order_is_deterministic_and_dependency_first() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-order-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("entry.ax"),
            "contract root(value: u32) -> u32 { requires value > 0; ensures result == middle(value); }\n\
             contract middle(value: u32) -> u32 { requires value > 0; ensures result == leaf(value); }\n\
             contract leaf(value: u32) -> u32 { requires value > 0; ensures result == value; }\n",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let first = load(root.join("synthetix.toml")).unwrap();
        let second = load(root.join("synthetix.toml")).unwrap();
        assert_eq!(first.verification_order, second.verification_order);
        let positions = first
            .verification_order
            .iter()
            .enumerate()
            .map(|(index, id)| (id.name.as_str(), index))
            .collect::<HashMap<_, _>>();
        assert!(positions["leaf"] < positions["middle"]);
        assert!(positions["middle"] < positions["root"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_deep_postcondition_counterexample_after_verified_summaries() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-deep-counterexample-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("entry.ax"),
            "contract level0(value: u32) -> u32 { requires value > 0; ensures result == value; }\n\
             contract level1(value: u32) -> u32 { requires value > 0; ensures result == level0(value); }\n\
             contract level2(value: u32) -> u32 { requires value > 0; ensures result == level1(value); }\n\
             contract root(value: u32) -> u32 { requires value > 0; ensures result == level2(value); }\n",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        let mut verified = HashMap::new();
        let root_id = ContractId {
            source: fs::canonicalize(root.join("entry.ax")).unwrap(),
            name: "root".to_string(),
        };
        for id in &project.verification_order {
            if *id == root_id {
                break;
            }
            let linked = project
                .contracts
                .iter()
                .find(|linked| ContractId::from(*linked) == *id)
                .unwrap();
            let proof = project
                .verify_compositional_with_verified_summaries(linked, &Expr::Arg(0), &verified)
                .unwrap();
            assert_eq!(proof.proof, Some(axiom_verify::ProofResult::Verified));
            verified.insert(id.clone(), linked.contract.clone());
        }
        let linked_root = project
            .contracts
            .iter()
            .find(|linked| ContractId::from(*linked) == root_id)
            .unwrap();
        let proof = project
            .verify_compositional_with_verified_summaries(linked_root, &Expr::Const(0), &verified)
            .unwrap();
        assert!(matches!(
            proof.proof,
            Some(axiom_verify::ProofResult::Counterexample(_))
        ));
        assert_eq!(proof.diagnostic, None);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn composes_imported_requires_and_ensures_through_project_api() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-compositional-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("positive.ax"),
            "export contract positive(value: u32) -> u32 {\n requires value > 0;\n ensures result == value;\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { positive } from \"./positive.ax\";\ncontract total(value: u32) -> u32 {\n requires value > 0;\n ensures result == positive(value);\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        let linked = project
            .contracts
            .iter()
            .find(|item| item.contract.name == "total")
            .unwrap();
        let proof = project.verify_compositional(linked, &Expr::Arg(0)).unwrap();
        assert_eq!(proof.proof, Some(axiom_verify::ProofResult::Verified));
        assert_eq!(proof.diagnostic, None);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_call_precondition_diagnostic_keeps_source_location() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-call-location-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("positive.ax"),
            "export contract positive(value: u32) -> u32 { requires value > 0; ensures result == value; }",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { positive } from \"./positive.ax\";\ncontract total(value: u32) -> u32 {\n ensures result == positive(value);\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        let linked = project
            .contracts
            .iter()
            .find(|item| item.contract.name == "total")
            .unwrap();
        let proof = project.verify_compositional(linked, &Expr::Arg(0)).unwrap();
        assert_eq!(proof.proof, None);
        assert!(matches!(
            proof.diagnostic,
            Some(axiom_verify::Diagnostic::CallPreconditionViolation {
                callee,
                span: Some(span),
            }) if callee == "positive" && span.line == 3
        ));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn validates_v31_page_data_and_component_usage() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-v31-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("logic.ax"),
            "export program toggle(done: bool) -> bool { gives answer equals (done != true); }",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            r#"
            import { toggle } from "./logic.ax";
            record Todo { title: text; done: bool; }
            component Help { show "도움말"; }
            page Todo {
                state todos: list<Todo> = [];
                state draft: text = "";
                persist todos;
                input draft placeholder "할 일";
                use Help;
                button "추가" adds todos with Todo { title: draft, done: false };
                list todos as todo {
                    show todo.title;
                    button "완료" updates todo.done with toggle(todo.done);
                }
            }
            "#,
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        let page = &project.pages[0].page;
        assert!(
            page.elements
                .iter()
                .all(|element| { !matches!(element, PageElement::Use { .. }) })
        );
        assert!(
            page.elements
                .iter()
                .any(|element| matches!(element, PageElement::List { .. }))
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_verified_fixed_arrays_out_of_application_state() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-verified-array-boundary-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("entry.ax"),
            "page Boundary { state values: [u32; 2] = []; }",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let error = load(root.join("synthetix.toml")).unwrap_err();
        assert!(error.contains("verified fixed arrays cannot be used as application state"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn links_fn_and_extern_without_treating_extern_as_synthesizable() {
        let root = std::env::temp_dir().join(format!(
            "synthetix-project-v45-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("logic.ax"),
            "export fn increment(value: u32) -> u32 { return value +% 1; ensures result == value +% 1; }\nexport extern fn read_count(key: u32) -> u32;",
        )
        .unwrap();
        fs::write(
            root.join("entry.ax"),
            "import { increment, read_count } from \"./logic.ax\"; contract total(value: u32) -> u32 { ensures result == value; }",
        )
        .unwrap();
        fs::write(
            root.join("synthetix.toml"),
            "[project]\nentry = \"entry.ax\"\ntarget = \"web\"\n",
        )
        .unwrap();

        let project = load(root.join("synthetix.toml")).unwrap();
        assert!(
            project
                .contracts
                .iter()
                .any(|item| { item.contract.kind == axiom_parser::DeclarationKind::Function })
        );
        assert!(
            project
                .contracts
                .iter()
                .any(|item| { item.contract.kind == axiom_parser::DeclarationKind::Extern })
        );

        fs::remove_dir_all(root).unwrap();
    }
}
