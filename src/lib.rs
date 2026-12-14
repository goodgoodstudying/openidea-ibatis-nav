//! iBATIS 2.x sqlMap 导航插件（OpenIDEA）。
//!
//! 解决 iBATIS 2.x 项目里最常见的一条手写字符串约定：
//!
//! ```java
//! dao.queryAll("UserMapper.queryById", map);
//! ```
//!
//! 对应 `UserMapper.xml` 里的：
//!
//! ```xml
//! <sqlMap namespace="UserMapper">
//!     <select id="queryById" parameterClass="java.util.HashMap">
//! ```
//!
//! 能力：
//! * Java 侧字面量 `"命名空间.语句id"` → XML 语句 `id`（Ctrl+Click / Go to Definition）；
//! * XML 侧语句 `id` → 项目里所有调用点（可多选），`resultMap="…"` → `resultMap id`；
//! * Java 侧 `"命名空间.` 之后的语句 id 补全；
//! * 两侧编辑区左侧的 gutter 跳转箭头；
//! * 悬停显示语句的 SQL、参数/结果类型；
//! * 解析不到的语句 key 标黄；
//! * `"NS." + "id"` 这类拼接字面量同样支持；
//! * 命令 `copy-reference`：把光标处的全限定语句名复制到剪贴板。
//!
//! 两个方向走的是不同的数据源，这一点决定了实现方式：
//! * **Java → XML** 只需工程索引（`find_files`）+ 读文件，毫秒级；
//! * **XML → Java** 必须全项目文本搜索（`search_text`），而编辑器 provider 只有
//!   50ms 软预算、500ms 硬中断。所以这里不按语句逐条搜，而是**按命名空间一次搜完**
//!   全部 `"namespace.` 前缀命中并缓存；即便某次调用因为超预算被宿主丢弃，缓存也
//!   已经填好，下一次点击就是纯内存命中。

mod java;
mod sqlmap;
mod text;

use openidea_plugin::diagnostics::{Diagnostic, DiagnosticsProvider};
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::providers::{CompletionItem, CompletionKind, Document, LineMarker, Providers};
use openidea_plugin::{
    Error, Invocation, Location, NotificationLevel, Plugin, Position, Project, Range, Severity, TextQuery, host,
    register_plugin,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use java::{key_of, scan_literals};
use sqlmap::SqlMap;
use text::{col_to_byte, contains, Positions};

/// 找不到对应 XML 的命名空间，这次多久之内不再重复查找。
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
/// 每个工程最多缓存多少个命名空间的解析结果。
const MAX_NAMESPACES: usize = 2048;
/// 一次预热最多收多少个调用点。
const MAX_USAGES: u32 = 2_000;
/// 一个文件最多返回多少个 gutter 箭头。
const MAX_MARKERS: usize = 80;
/// 悬停卡片里最多显示多少字符的 SQL。
const MAX_HOVER_CHARS: usize = 600;

/// 一个工程的缓存，工程文件一改（`generation` 变化）整体失效。
#[derive(Default)]
struct Cache {
    generation: u64,
    /// 命名空间 → (查询时间, 声明该命名空间的全部 XML 路径；空表示确认没有)。
    ///
    /// 多模块仓库里两个模块各有一份同名 namespace 是合法的（各自独立的
    /// SqlMapClient），所以一个命名空间可能对应多个文件。
    namespaces: BTreeMap<String, (Instant, Vec<String>)>,
    /// XML 路径 → 已解析内容。
    files: BTreeMap<String, Arc<SqlMap>>,
    /// `命名空间.语句id` → Java 调用点。
    usages: BTreeMap<String, Vec<Location>>,
    /// 已经做过「整命名空间预热」的命名空间。
    warmed: BTreeSet<String>,
}

#[derive(Default)]
pub struct IbatisNavigator {
    caches: BTreeMap<String, Cache>,
}

impl IbatisNavigator {
    fn reset_if_stale(&mut self, root: &str, generation: u64) {
        let cache = self.caches.entry(root.to_owned()).or_default();
        if cache.generation != generation {
            cache.generation = generation;
            cache.namespaces.clear();
            cache.files.clear();
            cache.usages.clear();
            cache.warmed.clear();
        }
    }

    /// 读并解析一个 XML，同一工程代次内按路径缓存。
    fn load(&mut self, project: &Project, root: &str, path: &str) -> Option<Arc<SqlMap>> {
        if let Some(map) = self.caches.get(root).and_then(|c| c.files.get(path)) {
            return Some(map.clone());
        }
        let text = project.read_file(path).ok()?;
        let map = Arc::new(sqlmap::parse(&text));
        if let Some(cache) = self.caches.get_mut(root) {
            cache.files.insert(path.to_owned(), map.clone());
        }
        Some(map)
    }

    /// 命名空间对应的**所有** sqlMap 文件。
    ///
    /// 先按文件名猜（`UserMapper` → `**/UserMapper.xml`，走工程索引，最便宜），
    /// 猜不到再在全项目 XML 里搜 `namespace="…"`（命名空间与文件名不一致的工程）。
    /// 两条路都会把**全部**命中收齐：多模块项目里同名命名空间很常见，只认第一个
    /// 会让另一个模块的语句被误判成不存在。
    fn sql_maps(&mut self, project: &Project, ns: &str) -> Vec<(String, Arc<SqlMap>)> {
        let Ok(root) = project.root() else {
            return Vec::new();
        };
        let generation = project.generation().unwrap_or(0);
        self.reset_if_stale(&root, generation);

        if let Some((at, paths)) = self.caches.get(&root).and_then(|c| c.namespaces.get(ns)) {
            if paths.is_empty() {
                if at.elapsed() < NEGATIVE_TTL {
                    return Vec::new();
                }
            } else {
                let paths = paths.clone();
                let hits: Vec<(String, Arc<SqlMap>)> = paths
                    .iter()
                    .filter_map(|path| self.load(project, &root, path).map(|map| (path.clone(), map)))
                    .collect();
                if !hits.is_empty() {
                    return hits;
                }
            }
        }

        let mut paths: Vec<String> = Vec::new();
        if java::is_namespace(ns) {
            for path in project.find_files(&format!("**/{ns}.xml"), 8).unwrap_or_default() {
                if let Some(map) = self.load(project, &root, &path)
                    && map.namespace.as_ref().is_some_and(|n| n.name == ns)
                {
                    push_unique(&mut paths, path);
                }
            }
        }
        if let Ok(found) = project.search_text(&namespace_query(ns), 32) {
            for m in &found.matches {
                let path = m.location.path.clone();
                if paths.iter().any(|p| *p == path) {
                    continue;
                }
                if let Some(map) = self.load(project, &root, &path)
                    && map.namespace.as_ref().is_some_and(|n| n.name == ns)
                {
                    push_unique(&mut paths, path);
                }
            }
        }

        let hits: Vec<(String, Arc<SqlMap>)> =
            paths.iter().filter_map(|path| self.load(project, &root, path).map(|map| (path.clone(), map))).collect();
        if let Some(cache) = self.caches.get_mut(&root) {
            if cache.namespaces.len() >= MAX_NAMESPACES {
                cache.namespaces.retain(|_, (at, paths)| !paths.is_empty() && at.elapsed() < NEGATIVE_TTL);
            }
            cache.namespaces.insert(ns.to_owned(), (Instant::now(), paths));
        }
        hits
    }

    /// 把一个命名空间的全部调用点一次性查好（一条前缀搜索覆盖所有语句）。
    ///
    /// 搜索本身可能要 100ms 上下，编辑路径上这次结果会被宿主丢弃，但缓存是留下了；
    /// 之后任何一次 `definition` / `line_markers` 都是纯内存命中。
    fn warm(&mut self, project: &Project, root: &str, ns: &str) {
        if self.caches.get(root).is_some_and(|c| c.warmed.contains(ns)) {
            return;
        }
        let query = TextQuery {
            pattern: format!("\"{ns}."),
            regex: false,
            case_sensitive: true,
            whole_word: false,
            include: vec!["**/*.java".into()],
            ..Default::default()
        };
        // 失败（多半是被 500ms 硬中断）就先不标记，下次再试。
        let Ok(found) = project.search_text(&query, MAX_USAGES) else {
            return;
        };

        let mut by_key: BTreeMap<String, Vec<Location>> = BTreeMap::new();
        for m in &found.matches {
            let line = m.location.range.start.line;
            let Some(byte) = col_to_byte(&m.line, m.location.range.start.character) else {
                continue;
            };
            let Some((id, col)) = java::id_at(ns, &m.line, byte) else {
                continue;
            };
            let path = m.location.path.clone();
            let range = Range::new(Position::new(line, col), Position::new(line, col + text::utf16_len(&id)));
            let entry: &mut Vec<Location> = by_key.entry(format!("{ns}.{id}")).or_default();
            if !entry.iter().any(|l| l.path == path && l.range.start == range.start) {
                entry.push(Location { path, range });
            }
        }

        // 该命名空间下没有命中的语句统一记成空结果，避免以后重复搜索。
        let mut empty_keys = Vec::new();
        for (_, map) in self.sql_maps(project, ns) {
            for stmt in &map.statements {
                empty_keys.push(format!("{ns}.{}", stmt.name.name));
            }
        }
        if let Some(cache) = self.caches.get_mut(root) {
            for key in empty_keys {
                cache.usages.entry(key).or_default();
            }
            for (key, locations) in by_key {
                cache.usages.insert(key, locations);
            }
            cache.warmed.insert(ns.to_owned());
        }
    }

    /// `命名空间.语句id` 的 Java 调用点：优先用缓存，冷启动时先做一次整命名空间预热。
    fn usages(&mut self, project: &Project, ns: &str, id: &str) -> Vec<Location> {
        let Ok(root) = project.root() else {
            return Vec::new();
        };
        let generation = project.generation().unwrap_or(0);
        self.reset_if_stale(&root, generation);
        let key = format!("{ns}.{id}");
        if let Some(hit) = self.caches.get(&root).and_then(|c| c.usages.get(&key)) {
            return hit.clone();
        }
        self.warm(project, &root, ns);
        self.caches.get(&root).and_then(|c| c.usages.get(&key)).cloned().unwrap_or_default()
    }

    /// 光标处的语句 id → Java 调用点。
    fn xml_definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        let map = sqlmap::parse(&doc.text);
        let Some(ns) = map.namespace.as_ref().map(|n| n.name.clone()) else {
            return Vec::new();
        };
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        if let Some(stmt) = map.statements.iter().find(|s| contains(s.name.range, at)) {
            return self.usages(&project, &ns, &stmt.name.name);
        }
        // `resultMap="x"` 或 `resultMap="命名空间.x"`：本文件或另一个 sqlMap 里的定义。
        if let Some(r) = map.result_refs.iter().find(|r| contains(r.range, at)) {
            let (target_ns, id) = match r.name.rsplit_once('.') {
                Some((ns, id)) => (ns.to_owned(), id.to_owned()),
                None => (ns.clone(), r.name.clone()),
            };
            if target_ns == ns {
                if let Some(def) = map.result_maps.iter().find(|d| d.name == id) {
                    return vec![Location { path: doc.path.clone(), range: def.range }];
                }
            } else {
                for (path, other) in self.sql_maps(&project, &target_ns) {
                    if let Some(def) = other.result_maps.iter().find(|d| d.name == id) {
                        return vec![Location { path, range: def.range }];
                    }
                }
            }
        }
        Vec::new()
    }

    /// Java 里的 `"命名空间.语句id"` → XML 语句 id。
    fn java_definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        let literals = java::scan_merged(&doc.text);
        let mut positions = Positions::new(&doc.text);
        for lit in &literals {
            if !contains(positions.range(lit.start, lit.end), at) {
                continue;
            }
            let Some((ns, id)) = key_of(&lit.text) else {
                return Vec::new();
            };
            let Some(project) = host::project_of(&doc.path) else {
                return Vec::new();
            };
            // 同名命名空间可能有多份文件：每一份里的同 id 都给出来。
            return self
                .sql_maps(&project, ns)
                .iter()
                .flat_map(|(path, map)| {
                    map.statements
                        .iter()
                        .filter(|s| s.name.name == id)
                        .map(|s| Location { path: path.clone(), range: s.name.range })
                })
                .collect();
        }
        Vec::new()
    }

    /// Java 侧：每个能解析的 key 一个箭头，指向 XML 语句 id。
    fn java_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        let literals = java::scan_merged(&doc.text);
        let mut positions = Positions::new(&doc.text);
        let mut out = Vec::new();
        for lit in &literals {
            if out.len() >= MAX_MARKERS {
                break;
            }
            let Some((ns, id)) = key_of(&lit.text) else {
                continue;
            };
            let start = positions.of(lit.start);
            let mut hit = None;
            for (path, map) in self.sql_maps(&project, ns) {
                if let Some(stmt) = map.statements.iter().find(|s| s.name.name == id) {
                    hit = Some((path, stmt.name.range));
                    break;
                }
            }
            let Some((path, range)) = hit else {
                continue;
            };
            let file = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
            out.push(LineMarker {
                line: start.line,
                icon: Some("implemented".into()),
                tooltip: format!("跳转到 {file}: {id}"),
                target: Some(Location { path, range }),
            });
        }
        out
    }

    /// XML 侧：语句 id 一个箭头，指向第一个 Java 调用点。
    ///
    /// 顺带承担预热：宿主在打开/编辑 XML 时会调用 `line_markers`，这里把整个命名空间
    /// 的调用点查好，用户真正 Ctrl+Click 时就是缓存命中。
    fn xml_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        let map = sqlmap::parse(&doc.text);
        let Some(ns) = map.namespace.as_ref().map(|n| n.name.clone()) else {
            return Vec::new();
        };
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        let Ok(root) = project.root() else {
            return Vec::new();
        };
        self.reset_if_stale(&root, project.generation().unwrap_or(0));
        let warm = !self.caches.get(&root).is_some_and(|c| c.warmed.contains(&ns));
        if warm {
            self.warm(&project, &root, &ns);
        }
        if warm {
            // 预热这次很可能是超预算被丢弃的：先不给箭头，下一次就有数据了。
            return Vec::new();
        }
        let Some(cache) = self.caches.get(&root) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for stmt in &map.statements {
            if out.len() >= MAX_MARKERS {
                break;
            }
            let Some(first) = cache.usages.get(&format!("{ns}.{}", stmt.name.name)).and_then(|v| v.first()) else {
                continue;
            };
            let file = first.path.rsplit(['/', '\\']).next().unwrap_or(&first.path).to_owned();
            out.push(LineMarker {
                line: stmt.name.range.start.line,
                icon: Some("implementing".into()),
                tooltip: format!("{} 处调用，跳转到 {file}:{}", cache.usages[&format!("{ns}.{}", stmt.name.name)].len(), first.range.start.line + 1),
                target: Some(first.clone()),
            });
        }
        out
    }
}

/// 去重追加。
fn push_unique(paths: &mut Vec<String>, path: String) {
    if !paths.iter().any(|p| *p == path) {
        paths.push(path);
    }
}

/// 在项目里按 `namespace="…"` 找 sqlMap 文件。
fn namespace_query(ns: &str) -> TextQuery {
    let mut escaped = String::with_capacity(ns.len() + 8);
    for c in ns.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    TextQuery {
        pattern: format!(r#"namespace\s*=\s*["']{escaped}["']"#),
        regex: true,
        case_sensitive: true,
        include: vec!["**/*.xml".into()],
        ..Default::default()
    }
}

/// 语句的悬停卡片：标签、参数/结果类型、SQL 正文。
fn statement_markdown(path: &str, ns: &str, stmt: &sqlmap::Statement) -> String {
    let mut md = format!("**`{ns}.{}`** · `{}`\n\n", stmt.name.name, stmt.tag);
    let mut attrs = Vec::new();
    if let Some(p) = &stmt.parameter_class {
        attrs.push(format!("parameterClass: `{p}`"));
    }
    if let Some(r) = &stmt.result_class {
        attrs.push(format!("resultClass: `{r}`"));
    }
    if let Some(r) = &stmt.result_map {
        attrs.push(format!("resultMap: `{r}`"));
    }
    if !attrs.is_empty() {
        md.push_str(&attrs.join(" · "));
        md.push_str("\n\n");
    }
    if !stmt.body.is_empty() {
        let body: String = stmt.body.chars().take(MAX_HOVER_CHARS).collect();
        md.push_str("```sql\n");
        md.push_str(&body);
        if stmt.body.chars().count() > MAX_HOVER_CHARS {
            md.push_str("\n…");
        }
        md.push_str("\n```\n\n");
    }
    md.push_str(&format!("`{}`", file_name(path)));
    md
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

impl IbatisNavigator {
    fn java_hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        let literals = java::scan_merged(&doc.text);
        let mut positions = Positions::new(&doc.text);
        for lit in &literals {
            let range = positions.range(lit.start, lit.end);
            if !contains(range, at) {
                continue;
            }
            let Some((ns, id)) = key_of(&lit.text) else {
                return None;
            };
            let Some(project) = host::project_of(&doc.path) else {
                return None;
            };
            for (path, map) in self.sql_maps(&project, ns) {
                if let Some(stmt) = map.statements.iter().find(|s| s.name.name == id) {
                    return Some(Hover::new(statement_markdown(&path, ns, stmt)).range(range));
                }
            }
            return None;
        }
        None
    }

    fn xml_hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        let map = sqlmap::parse(&doc.text);
        if let Some(stmt) = map.statements.iter().find(|s| contains(s.name.range, at)) {
            let ns = map.namespace.as_ref().map(|n| n.name.as_str()).unwrap_or_default();
            return Some(Hover::new(statement_markdown(&doc.path, ns, stmt)).range(stmt.name.range));
        }
        if let Some(r) = map.result_refs.iter().find(|r| contains(r.range, at)) {
            return Some(Hover::new(format!("**resultMap** `{}`", r.name)).range(r.range));
        }
        None
    }

    /// 把光标处的语句名复制到剪贴板（命令 `copy-reference`）。
    fn copy_reference(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let editor = ctx.editor().ok_or("没有打开的编辑器")?;
        let language = editor.language();
        let doc = editor.document()?;
        let caret = editor.selections()?.first().map(|r| r.start).ok_or("没有光标位置")?;

        let value = if language == "xml" {
            let map = sqlmap::parse(&doc.text);
            let ns = map.namespace.as_ref().map(|n| n.name.clone());
            map.statements
                .iter()
                .find(|s| contains(s.name.range, caret))
                .and_then(|s| ns.as_ref().map(|ns| format!("{ns}.{}", s.name.name)))
        } else {
            let literals = java::scan_merged(&doc.text);
            let mut positions = Positions::new(&doc.text);
            let mut found = None;
            for lit in &literals {
                let range = positions.range(lit.start, lit.end);
                if contains(range, caret)
                    && let Some((ns, id)) = key_of(&lit.text)
                {
                    found = Some(format!("{ns}.{id}"));
                    break;
                }
            }
            found
        };

        let Some(value) = value else {
            host::notify(NotificationLevel::Warning, "iBATIS Navigator", "光标不在 iBATIS 语句 key 上");
            return Ok(None);
        };
        host::copy_to_clipboard(&value)?;
        host::notify(NotificationLevel::Info, "iBATIS Navigator", &format!("已复制 {value}"));
        Ok(None)
    }
}

impl HoverProvider for IbatisNavigator {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        if doc.language == "xml" {
            self.xml_hover(doc, at)
        } else if doc.language == "java" {
            self.java_hover(doc, at)
        } else {
            None
        }
    }
}

impl DiagnosticsProvider for IbatisNavigator {
    /// 命名空间存在、但语句 id 不存在时标黄。命名空间本身找不到时保持安静 ——
    /// 那可能指向别的模块或外部配置，误报比漏报更烦。
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        if doc.language != "java" {
            return Vec::new();
        }
        let Some(project) = host::project_of(&doc.path) else {
            return Vec::new();
        };
        let literals = java::scan_merged(&doc.text);
        let mut positions = Positions::new(&doc.text);
        let mut out = Vec::new();
        for lit in &literals {
            let Some((ns, id)) = key_of(&lit.text) else {
                continue;
            };
            let maps = self.sql_maps(&project, ns);
            if maps.is_empty() {
                continue;
            }
            if maps.iter().any(|(_, map)| map.statements.iter().any(|s| s.name.name == id)) {
                continue;
            }
            // 多模块共用同名命名空间：可能真正的声明在没索引到的那一份里，不报警。
            if maps.len() > 1 {
                continue;
            }
            let range = positions.range(lit.start, lit.end);
            out.push(Diagnostic {
                code: Some("ibatis-unresolved".into()),
                ..Diagnostic::new(range, Severity::Warning, format!("sqlMap 里没有语句 {ns}.{id}"))
            });
        }
        out
    }
}

impl Providers for IbatisNavigator {
    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        if doc.language == "xml" { self.xml_definition(doc, at) } else { self.java_definition(doc, at) }
    }

    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        if doc.language == "xml" {
            self.xml_markers(doc)
        } else if doc.language == "java" {
            self.java_markers(doc)
        } else {
            Vec::new()
        }
    }

    fn completion(&mut self, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
        if doc.language != "java" {
            return Vec::new();
        }
        let literals = scan_literals(&doc.text);
        let mut positions = Positions::new(&doc.text);
        for lit in &literals {
            let range = positions.range(lit.start, lit.end);
            if !contains(range, at) {
                continue;
            }
            // 只有已经敲到 `命名空间.` 之后才提示语句 id。
            let Some((ns, typed)) = lit.text.rsplit_once('.') else {
                return Vec::new();
            };
            if !java::is_namespace(ns) || !typed.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                return Vec::new();
            }
            let Some(project) = host::project_of(&doc.path) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for (_, map) in self.sql_maps(&project, ns) {
                out.extend(
                    map.statements
                        .iter()
                        .filter(|s| s.name.name.starts_with(typed))
                        .map(|s| CompletionItem {
                            replace: Some(range),
                            detail: Some(ns.to_owned()),
                            ..CompletionItem::new(&format!("{ns}.{}", s.name.name), CompletionKind::Function)
                        }),
                );
            }
            return out;
        }
        Vec::new()
    }
}

impl Plugin for IbatisNavigator {
    fn run_command(&mut self, id: &str, ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "copy-reference" => self.copy_reference(ctx),
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }
}

register_plugin!(IbatisNavigator, providers, hover, diagnostics);

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个最小的 iBATIS 工程样例：XML + 两个调用点。
    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<sqlMap namespace="UserMapper">
    <select id="queryById" parameterClass="java.util.HashMap">
        select * from T_USER
    </select>
    <select id="unused" parameterClass="java.util.HashMap">select 1</select>
</sqlMap>"#;

    const JAVA: &str = r#"
class ServiceUserMapper {
    void a() { dao.queryAll("UserMapper.queryById", map); }
    void b() { dao.queryAll("UserMapper.queryById", map); }
    void c() { dao.delete("UserMapper.delete", map); }
}
"#;

    #[test]
    fn parses_fixture_pair() {
        let map = sqlmap::parse(XML);
        assert_eq!(map.namespace.unwrap().name, "UserMapper");
        assert_eq!(map.statements.len(), 2);
        let keys: Vec<String> = scan_literals(JAVA)
            .into_iter()
            .filter_map(|l| key_of(&l.text).map(|(ns, id)| format!("{ns}.{id}")))
            .collect();
        assert_eq!(keys, ["UserMapper.queryById", "UserMapper.queryById", "UserMapper.delete"]);
    }

    /// 回归（评审 P2）：文本块里有中文/emoji 时，provider 入口不能 panic，
    /// 并且后续的真实语句 key 仍应解析到 XML。
    #[test]
    fn definition_survives_a_unicode_text_block() {
        let mock = openidea_plugin::mock::MockHost::install();
        mock.add_file("/project/sql/UserMapper.xml", XML);
        let text = "class T {\n    String sql = \"\"\"\n        中文 😀\n        \"\"\";\n    void f() { dao.queryAll(\"UserMapper.queryById\", map); }\n}\n";
        let byte = text.find("\"UserMapper.queryById\"").unwrap() + 1 + "UserMapper.".len();
        let mut positions = Positions::new(text);
        let at = positions.of(byte);
        let doc = Document {
            path: "/project/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: text.into(),
        };
        let out = IbatisNavigator::default().definition(&doc, at);
        assert_eq!(out.len(), 1, "文本块之后的 key 应解析到 XML 语句");
        assert!(out[0].path.ends_with("UserMapper.xml"));
    }

    #[test]
    fn hover_shows_the_statement_sql() {
        let mock = openidea_plugin::mock::MockHost::install();
        mock.add_file("/project/sql/UserMapper.xml", XML);
        let doc = Document {
            path: "/project/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: JAVA.into(),
        };
        let byte = JAVA.find("\"UserMapper.queryById\"").unwrap() + 1 + "UserMapper.".len();
        let mut positions = Positions::new(JAVA);
        let at = positions.of(byte);
        let hover = IbatisNavigator::default().hover(&doc, at).expect("应有悬停内容");
        assert!(hover.markdown.contains("UserMapper.queryById"), "{}", hover.markdown);
        assert!(hover.markdown.contains("```sql"), "{}", hover.markdown);
        assert!(hover.markdown.contains("UserMapper.xml"), "{}", hover.markdown);
    }

    #[test]
    fn diagnostics_flag_only_unknown_statement_ids() {
        let mock = openidea_plugin::mock::MockHost::install();
        mock.add_file("/project/sql/UserMapper.xml", XML);
        let text = "class T {\n    void f() {\n        dao.query(\"UserMapper.queryById\");\n        dao.query(\"UserMapper.queryByIde\");\n        java.util.HashMap m = null;\n    }\n}\n";
        let doc = Document {
            path: "/project/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: text.into(),
        };
        let found = IbatisNavigator::default().diagnostics(&doc);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("UserMapper.queryByIde"), "{}", found[0].message);
    }

    const TWO_MODULES: &str = r#"<sqlMap namespace="UserMapper"><select id="findByEmail">select 'a'</select></sqlMap>"#;

    fn two_modules() -> openidea_plugin::mock::MockHost {
        let mock = openidea_plugin::mock::MockHost::install();
        mock.add_file("/project/module-a/sql/UserMapper.xml", TWO_MODULES);
        mock.add_file(
            "/project/module-b/sql/UserMapper.xml",
            r#"<sqlMap namespace="UserMapper"><select id="findById">select 'b'</select></sqlMap>"#,
        );
        mock
    }

    /// 回归（评审 P2）：两个模块各有一份同名 namespace 时，另一个模块里的合法 key
    /// 不能被当成"语句不存在"。
    #[test]
    fn shared_namespace_across_modules_is_not_flagged() {
        let _mock = two_modules();
        let text = "class T { void f() { dao.query(\"UserMapper.findById\"); dao.query(\"UserMapper.findByEmail\"); } }";
        let doc = Document {
            path: "/project/module-b/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: text.into(),
        };
        let found = IbatisNavigator::default().diagnostics(&doc);
        assert!(found.is_empty(), "不应误报：{found:?}");
    }

    /// 多份同名命名空间都找不到这个 id 时，无法判断声明在哪一份里，保持安静。
    #[test]
    fn ambiguous_namespace_suppresses_the_warning() {
        let _mock = two_modules();
        let text = "class T { void f() { dao.query(\"UserMapper.nope\"); } }";
        let doc = Document {
            path: "/project/module-b/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: text.into(),
        };
        assert!(IbatisNavigator::default().diagnostics(&doc).is_empty());
    }

    /// 跳转要落到真正声明了这个语句的那一份文件。
    #[test]
    fn definition_searches_every_map_of_a_namespace() {
        let _mock = two_modules();
        let text = "class T { void f() { dao.query(\"UserMapper.findById\"); } }";
        let byte = text.find("\"UserMapper.findById\"").unwrap() + 1 + "UserMapper.".len();
        let mut positions = Positions::new(text);
        let at = positions.of(byte);
        let doc = Document {
            path: "/project/module-b/Service.java".into(),
            language: "java".into(),
            version: 1,
            text: text.into(),
        };
        let out = IbatisNavigator::default().definition(&doc, at);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].path.contains("module-b"), "{}", out[0].path);
    }

    #[test]
    fn java_literal_covers_caret() {
        let text = JAVA;
        let literals = scan_literals(text);
        let mut positions = Positions::new(text);
        let target = literals[0].clone();
        let range = positions.range(target.start, target.end);
        assert!(contains(range, range.start));
        assert!(contains(range, Position::new(range.start.line, range.start.character + 3)));
        assert!(!contains(range, Position::new(range.start.line, range.start.character.saturating_sub(2))));
    }
}
