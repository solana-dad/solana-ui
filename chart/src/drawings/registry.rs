//! Port of raze-charts `src/drawings/registry.ts`.
//!
//! Drawing-tool registry (AD-03). Every drawing kind, built-in or host-defined,
//! is a [`DrawingToolDefinition`] registered here; paint, hit-testing, anchor
//! counts, defaults and the tool catalogue (sidebar, objects tree, settings)
//! all read from this one table instead of per-kind if/else chains.
//!
//! The registry is page-wide, like custom elements: a tool registered once is
//! available to every widget on the page. Here that is one registry per
//! thread (the definitions hold `Rc`s), which is every chart of the window.
//! Built-ins register lazily on first access.
//!
//! The TypeScript's console warnings are kept for the host
//! ([`take_drawing_tool_warnings`]); its TypeErrors are `Err(message)`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::drawings::tools::builtin_drawing_tools;
use crate::drawings::tools::common::is_js_space;
use crate::drawings::types::{DrawingAnchorSpec, DrawingPropField, DrawingPropFieldType, DrawingProps, DrawingToolDefinition};

/// A registered tool with its props type erased: every definition is,
/// in Rust.
pub type RegisteredDrawingTool = DrawingToolDefinition;

/// Tool ids are stored in saved layouts, so they are restricted to a stable,
/// portable shape: `/^[a-z][a-z0-9_]*$/`.
fn is_tool_id(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

const ID_PATTERN: &str = "/^[a-z][a-z0-9_]*$/";

// Icon markup is inserted as trusted SVG by the sidebar, so it is checked
// against an allowlist, not a denylist: static shape and paint elements only,
// presentation attributes separated by HTML whitespace, and values with no
// markup, entities or CSS escapes. url() may only name the icon's own
// fragments (`url(#gradient)`). Anything this tokenizer does not recognise
// rejects the icon: a comment, CDATA, a "/" or a quote between attributes, an
// unknown element or attribute. So the HTML parser never sees an element or
// attribute (an event handler, a link) that this check did not.

/// `ICON_ELEMENTS`.
fn icon_element_allowed(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "svg"
            | "g"
            | "path"
            | "circle"
            | "ellipse"
            | "rect"
            | "line"
            | "polyline"
            | "polygon"
            | "defs"
            | "lineargradient"
            | "radialgradient"
            | "stop"
            | "clippath"
            | "mask"
    )
}

/// `ICON_ATTRIBUTES`: geometry and presentation attributes. The prefix
/// families (fill-*, stroke-*, stop-*, clip-*, *units) hold only paint and
/// layout properties.
fn icon_attribute_allowed(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let b = n.as_bytes();
    let fixed = matches!(
        n.as_str(),
        "xmlns"
            | "xmlns:xlink"
            | "version"
            | "viewbox"
            | "preserveaspectratio"
            | "width"
            | "height"
            | "r"
            | "d"
            | "points"
            | "pathlength"
            | "transform"
            | "id"
            | "class"
            | "role"
            | "aria-hidden"
            | "focusable"
            | "opacity"
            | "color"
            | "mask"
            | "offset"
            | "vector-effect"
            | "shape-rendering"
            | "gradienttransform"
            | "spreadmethod"
    );
    // [xy][12]?
    let xy = matches!(b, [b'x' | b'y'] | [b'x' | b'y', b'1' | b'2']);
    // [cfr][xy]
    let cfr = matches!(b, [b'c' | b'f' | b'r', b'x' | b'y']);
    // (fill|stroke|stop|clip)(-[a-z]+)?
    let family = ["fill", "stroke", "stop", "clip"].iter().any(|p| {
        n.strip_prefix(p).is_some_and(|rest| {
            rest.is_empty()
                || rest.strip_prefix('-').is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_lowercase()))
        })
    });
    // [a-z]*units
    let units = n.strip_suffix("units").is_some_and(|head| head.bytes().all(|c| c.is_ascii_lowercase()));
    fixed || xy || cfr || family || units
}

/// HTML's own whitespace (`[\t\n\f\r ]`), so a character the HTML tokenizer
/// does not treat as a separator never splits a token here either.
fn is_html_space(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// An unquoted attribute value character: `[^\t\n\f\r "'=<>`]`.
fn is_unquoted_value(c: u8) -> bool {
    !is_html_space(c) && !matches!(c, b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic()
}

/// One tag matched by `ICON_TAG`: its element and its `(name, value)`
/// attributes (the value with its quotes, empty when absent), and where it
/// ends.
struct IconTag {
    element: String,
    attributes: Vec<(String, String)>,
    end: usize,
}

/// `ICON_TAG` at `start`:
/// `<\/?([a-z][a-z0-9]*)((?:WS+[a-z][a-z0-9:-]*(?:WS*=WS*(?:"[^"]*"|'[^']*'|[^WS"'=<>`]+))?)*)WS*\/?>`
/// (case-insensitive). The grammar never needs to backtrack past one
/// attribute: a greedy parse that falls back from a failed attribute to the
/// tag's end finds exactly the match the regular expression finds.
fn match_icon_tag(s: &[u8], start: usize) -> Option<IconTag> {
    let mut i = start;
    if s.get(i) != Some(&b'<') {
        return None;
    }
    i += 1;
    if s.get(i) == Some(&b'/') {
        i += 1;
    }
    let name_start = i;
    if !s.get(i).copied().is_some_and(is_name_start) {
        return None;
    }
    while s.get(i).is_some_and(|c| c.is_ascii_alphanumeric()) {
        i += 1;
    }
    let element = String::from_utf8_lossy(&s[name_start..i]).into_owned();
    let mut attributes = Vec::new();
    loop {
        // One more attribute: WS+ name (WS* = WS* value)?
        let mut j = i;
        while s.get(j).copied().is_some_and(is_html_space) {
            j += 1;
        }
        if j == i || !s.get(j).copied().is_some_and(is_name_start) {
            break;
        }
        let attr_start = j;
        while s.get(j).is_some_and(|&c| c.is_ascii_alphanumeric() || c == b':' || c == b'-') {
            j += 1;
        }
        let name = String::from_utf8_lossy(&s[attr_start..j]).into_owned();
        let mut value = String::new();
        let mut k = j;
        while s.get(k).copied().is_some_and(is_html_space) {
            k += 1;
        }
        if s.get(k) == Some(&b'=') {
            k += 1;
            while s.get(k).copied().is_some_and(is_html_space) {
                k += 1;
            }
            let value_start = k;
            let parsed = match s.get(k) {
                Some(&q @ (b'"' | b'\'')) => s[k + 1..].iter().position(|&c| c == q).map(|close| k + 1 + close + 1),
                Some(&c) if is_unquoted_value(c) => {
                    while s.get(k).copied().is_some_and(is_unquoted_value) {
                        k += 1;
                    }
                    Some(k)
                }
                _ => None,
            };
            if let Some(end) = parsed {
                value = String::from_utf8_lossy(&s[value_start..end]).into_owned();
                j = end;
            }
        }
        attributes.push((name, value));
        i = j;
    }
    while s.get(i).copied().is_some_and(is_html_space) {
        i += 1;
    }
    if s.get(i) == Some(&b'/') {
        i += 1;
    }
    if s.get(i) != Some(&b'>') {
        return None;
    }
    Some(IconTag { element, attributes, end: i + 1 })
}

/// `/[<>&\\]|url\s*\((?!\s*['"]?#)/i`: markup, an entity, a CSS escape or an
/// external url() in an attribute value.
fn unsafe_value(value: &str) -> bool {
    if value.contains(['<', '>', '&', '\\']) {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find("url") {
        let rest = lower[from + at + 3..].trim_start_matches(is_js_space);
        if let Some(inner) = rest.strip_prefix('(') {
            let inner = inner.trim_start_matches(is_js_space);
            let inner = inner.strip_prefix(['\'', '"']).unwrap_or(inner);
            if !inner.starts_with('#') {
                return true;
            }
        }
        from += at + 1;
    }
    false
}

/// Why icon markup is unsafe or malformed, or "" when it is a static inline SVG.
pub fn drawing_icon_problem(icon: &str) -> String {
    // /^\s*<svg[\t\n\f\r >][\s\S]*<\/svg>\s*$/i
    let trimmed = icon.trim_matches(is_js_space);
    let t = trimmed.as_bytes();
    let framed = t.len() >= 11
        && t[..4].eq_ignore_ascii_case(b"<svg")
        && (is_html_space(t[4]) || t[4] == b'>')
        && t[t.len() - 6..].eq_ignore_ascii_case(b"</svg>");
    if !framed {
        return "must be one inline <svg>…</svg>".to_string();
    }
    let s = icon.as_bytes();
    let mut problem = String::new();
    let mut leftover_tag = false;
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'<' {
            if let Some(tag) = match_icon_tag(s, i) {
                if problem.is_empty() && !icon_element_allowed(&tag.element) {
                    problem = format!("<{}> is not allowed", tag.element);
                }
                for (name, value) in &tag.attributes {
                    if !problem.is_empty() {
                        break;
                    }
                    // The value keeps its quotes, which never contain the characters checked here.
                    if !icon_attribute_allowed(name) {
                        problem = format!("attribute \"{name}\" is not allowed");
                    } else if unsafe_value(value) {
                        problem = format!("\"{name}\" has <, >, &, \\ or an external url()");
                    }
                }
                i = tag.end;
                continue;
            }
            leftover_tag = true;
        }
        i += 1;
    }
    if !problem.is_empty() {
        return problem;
    }
    if leftover_tag {
        return "has a comment, CDATA or a malformed tag (separate attributes with spaces)".to_string();
    }
    String::new()
}

type Listener = Rc<dyn Fn()>;

#[derive(Default)]
struct Registry {
    /// In registration order (the TypeScript's Map).
    tools: Vec<Rc<RegisteredDrawingTool>>,
    aliases: HashMap<String, String>,
    listeners: Vec<(u64, Listener)>,
    next_listener: u64,
    builtins: Option<HashSet<String>>,
    warnings: Vec<String>,
}

impl Registry {
    fn get(&self, id: &str) -> Option<&Rc<RegisteredDrawingTool>> {
        self.tools.iter().find(|t| t.id == id)
    }

    fn add(&mut self, def: RegisteredDrawingTool) {
        for alias in &def.aliases {
            self.aliases.insert(alias.clone(), def.id.clone());
        }
        let def = Rc::new(def);
        match self.tools.iter().position(|t| t.id == def.id) {
            Some(at) => self.tools[at] = def,
            None => self.tools.push(def),
        }
    }

    fn is_builtin(&self, id: &str) -> bool {
        self.builtins.as_ref().is_some_and(|b| b.contains(id))
    }
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// Run `f` on the catalogue, the built-ins registered on first access.
fn catalogue<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        if registry.builtins.is_none() {
            // Built-ins are trusted (and validated by the tests), so they
            // register without the validator.
            let mut ids = HashSet::new();
            for tool in builtin_drawing_tools() {
                ids.insert(tool.id.clone());
                registry.add(tool);
            }
            registry.builtins = Some(ids);
        }
        f(&mut registry)
    })
}

/// Why a field is invalid, or "" when it is fine.
fn field_problem(field: &DrawingPropField) -> &'static str {
    let value = &field.default;
    match &field.field_type {
        DrawingPropFieldType::Color | DrawingPropFieldType::Text { .. } => {
            if value.is_string() {
                ""
            } else {
                "default must be a string"
            }
        }
        DrawingPropFieldType::Select { options } => {
            if options.iter().any(|option| value.as_str() == Some(option.value.as_str())) {
                ""
            } else {
                "default must be one of its options"
            }
        }
        DrawingPropFieldType::Number { .. } | DrawingPropFieldType::LineWidth => {
            if value.as_f64().is_some_and(f64::is_finite) {
                ""
            } else {
                "default must be a finite number"
            }
        }
        DrawingPropFieldType::LineStyle => {
            if value.as_f64().is_some_and(|v| [0., 1., 2., 3., 4.].contains(&v)) {
                ""
            } else {
                "default must be a line style 0-4"
            }
        }
        DrawingPropFieldType::Boolean => {
            if value.is_boolean() {
                ""
            } else {
                "default must be a boolean"
            }
        }
        DrawingPropFieldType::Levels => {
            let ok = value.as_array().is_some_and(|levels| {
                levels.iter().all(|level| level.get("value").and_then(|v| v.as_f64()).is_some_and(f64::is_finite))
            });
            if ok {
                ""
            } else {
                "default must be an array of { value } levels"
            }
        }
    }
}

fn problem_in(registry: &Registry, def: &RegisteredDrawingTool, replacing: Option<&str>) -> String {
    if !is_tool_id(&def.id) {
        return format!("id must match {ID_PATTERN} (it is stored in saved layouts)");
    }
    if def.title.is_empty() {
        return "title must be a non-empty string".to_string();
    }
    let icon_issue = drawing_icon_problem(&def.icon);
    if !icon_issue.is_empty() {
        return format!("icon {icon_issue} (icons are static SVG: no scripts, handlers, links or styles)");
    }
    let anchors_ok = match def.anchors {
        DrawingAnchorSpec::Count(n) => n >= 1,
        DrawingAnchorSpec::Path { min, max, .. } => min >= 1 && max.is_none_or(|max| max >= min),
    };
    if !anchors_ok {
        return "anchors must be a positive integer or { min, max?, finish: 'double-click' | 'enter' | 'either' }"
            .to_string();
    }
    for (key, field) in &def.props {
        let issue = field_problem(field);
        if !issue.is_empty() {
            return format!("props.{key}: {issue}");
        }
    }
    for name in std::iter::once(&def.id).chain(&def.aliases) {
        if !is_tool_id(name) {
            return format!("alias \"{name}\" must match {ID_PATTERN}");
        }
        let owner = registry.get(name).map(|t| t.id.clone()).or_else(|| registry.aliases.get(name).cloned());
        if let Some(owner) = owner.filter(|owner| Some(owner.as_str()) != replacing) {
            let hint = if owner == def.id { ", or pass { replace: true } to swap in a new version" } else { "" };
            return format!(
                "\"{name}\" is already used by \"{owner}\"; tool ids are page-wide, so prefix yours (for example \"acme_arrow\"){hint}"
            );
        }
    }
    String::new()
}

/// Why a definition cannot be registered (invalid, or its id or an alias is
/// taken by another tool), or "" when it can. `replacing` names the registered
/// tool the definition is about to replace, whose own id and aliases are free.
pub fn drawing_tool_problem(def: &RegisteredDrawingTool, replacing: Option<&str>) -> String {
    catalogue(|registry| problem_in(registry, def, replacing))
}

/// Optional contract hooks the runtime does not call yet, with what that means for a host.
const UNWIRED_HOOKS: [(&str, &str); 2] =
    [("validateProps", "props reach paint() unvalidated"), ("describe", "the objects tree shows the tool id")];

fn notify() {
    let listeners: Vec<Listener> = catalogue(|r| r.listeners.iter().map(|(_, l)| Rc::clone(l)).collect());
    for listener in listeners {
        listener();
    }
}

/// Options for [`define_drawing_tool`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefineDrawingToolOptions {
    /// Replace a host tool already registered under the same id instead of
    /// failing. Meant for development reloads, where re-running a module
    /// creates a new definition with new functions. Drawings of that kind keep
    /// their data and paint with the new definition from the next frame.
    /// Built-in tools cannot be replaced.
    pub replace: bool,
}

fn same_rc<T: ?Sized>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

/// The TypeScript's "same field values": equal data, the same functions.
fn same_definition(a: &RegisteredDrawingTool, b: &RegisteredDrawingTool) -> bool {
    a.id == b.id
        && a.title == b.title
        && a.icon == b.icon
        && a.group == b.group
        && a.aliases == b.aliases
        && a.anchors == b.anchors
        && a.props == b.props
        && a.text == b.text
        && Rc::ptr_eq(&a.paint, &b.paint)
        && Rc::ptr_eq(&a.hit_test, &b.hit_test)
        && same_rc(&a.handles, &b.handles)
        && same_rc(&a.constrain, &b.constrain)
        && same_rc(&a.validate_props, &b.validate_props)
        && same_rc(&a.describe, &b.describe)
}

/// Register a drawing tool and return its shared definition. The tool then
/// paints, hit-tests, drafts with its anchor count, undoes and round-trips
/// through save()/load() exactly like the built-ins, which use this same path.
///
/// Fails with a message naming the problem for an invalid definition or an
/// id (or alias) that is already registered. Registering an identical
/// definition again (one with the same field values and functions) is a
/// no-op. A new definition with new functions under the same id fails unless
/// `replace` is set.
pub fn define_drawing_tool(
    definition: RegisteredDrawingTool,
    options: DefineDrawingToolOptions,
) -> Result<Rc<RegisteredDrawingTool>, String> {
    let id = definition.id.clone();
    let outcome = catalogue(|registry| {
        if let Some(current) = registry.get(&id) {
            if same_definition(current, &definition) {
                return Ok((Rc::clone(current), false));
            }
        }
        let current_aliases = registry.get(&id).map(|current| current.aliases.clone());
        let replacing = if current_aliases.is_some() && options.replace { Some(id.as_str()) } else { None };
        let issue = if replacing.is_some() && registry.is_builtin(&id) {
            "built-in tools cannot be replaced".to_string()
        } else {
            problem_in(registry, &definition, replacing)
        };
        if !issue.is_empty() {
            return Err(format!("[raze-charts] defineDrawingTool(\"{id}\"): {issue}."));
        }
        for alias in current_aliases.unwrap_or_default() {
            registry.aliases.remove(&alias);
        }
        // Declared by the contract, but nothing calls them in this release:
        // say so instead of silently ignoring them.
        let hooks = [definition.validate_props.is_some(), definition.describe.is_some()];
        registry.add(definition);
        for ((hook, effect), defined) in UNWIRED_HOOKS.iter().zip(hooks) {
            if defined {
                registry.warnings.push(format!(
                    "[raze-charts] defineDrawingTool(\"{id}\"): {hook}() is not called yet ({effect}); see docs/drawings.md."
                ));
            }
        }
        Ok((Rc::clone(registry.get(&id).expect("just added")), true))
    })?;
    let (tool, changed) = outcome;
    if changed {
        notify();
    }
    Ok(tool)
}

/// Look a tool up by id or alias (for example TradingView's `extended`).
pub fn get_drawing_tool(id_or_alias: &str) -> Option<Rc<RegisteredDrawingTool>> {
    catalogue(|registry| {
        registry.get(id_or_alias).cloned().or_else(|| {
            let id = registry.aliases.get(id_or_alias)?;
            registry.get(id).cloned()
        })
    })
}

/// Every registered tool in registration order (built-ins first).
pub fn list_drawing_tools() -> Vec<Rc<RegisteredDrawingTool>> {
    catalogue(|registry| registry.tools.clone())
}

/// Unregister a host tool; `Ok(false)` when it was not registered. Built-in
/// tools cannot be removed. Drawings of a removed kind stay in the store and
/// in saved layouts but stop painting, with a one-time warning.
pub fn remove_drawing_tool(id: &str) -> Result<bool, String> {
    let removed = catalogue(|registry| {
        if registry.is_builtin(id) {
            return Err(format!("[raze-charts] removeDrawingTool(\"{id}\"): built-in tools cannot be removed."));
        }
        let Some(at) = registry.tools.iter().position(|t| t.id == id) else { return Ok(false) };
        let tool = registry.tools.remove(at);
        for alias in &tool.aliases {
            registry.aliases.remove(alias);
        }
        Ok(true)
    })?;
    if removed {
        notify();
    }
    Ok(removed)
}

/// Subscribe to registrations and removals (for example to rebuild a tool
/// picker). Call the returned function to unsubscribe.
pub fn on_drawing_tools_changed(listener: impl Fn() + 'static) -> impl FnOnce() {
    let key = catalogue(|registry| {
        let key = registry.next_listener;
        registry.next_listener += 1;
        registry.listeners.push((key, Rc::new(listener)));
        key
    });
    move || catalogue(|registry| registry.listeners.retain(|(k, _)| *k != key))
}

/// The warnings the TypeScript printed on the console since the last call.
pub fn take_drawing_tool_warnings() -> Vec<String> {
    catalogue(|registry| std::mem::take(&mut registry.warnings))
}

/// A tool's schema defaults as a fresh props object. Empty colour defaults
/// mean "follow the theme".
pub fn drawing_tool_defaults(id_or_alias: &str) -> DrawingProps {
    let mut out = DrawingProps::new();
    if let Some(tool) = get_drawing_tool(id_or_alias) {
        for (key, field) in &tool.props {
            out.insert(key.clone(), field.default.clone());
        }
    }
    out
}

/// Anchors a draft needs before it is committed: the fixed count, or the
/// maximum of a free-form tool (`usize::MAX`, the TypeScript's Infinity, when
/// double-click or Enter finishes it instead). Unknown tools need 0, so a
/// stale tool id never traps the pointer in drawing mode.
pub fn anchors_to_commit(id_or_alias: &str) -> usize {
    match get_drawing_tool(id_or_alias).map(|t| t.anchors) {
        None => 0,
        Some(DrawingAnchorSpec::Count(n)) => n,
        Some(DrawingAnchorSpec::Path { max, .. }) => max.unwrap_or(usize::MAX),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::drawings::types::{DrawingAnchorFinish, DrawingPropIssue};

    const TRIANGLE_ICON: &str = r#"<svg width="18" height="18" viewBox="0 0 18 18" fill="none"><path d="M9 3L15 15H3Z" stroke="currentColor"/></svg>"#;

    fn valid() -> RegisteredDrawingTool {
        RegisteredDrawingTool {
            id: "probe_tool".into(),
            title: "Probe".into(),
            icon: TRIANGLE_ICON.into(),
            group: None,
            aliases: Vec::new(),
            anchors: DrawingAnchorSpec::Count(2),
            props: Vec::new(),
            text: false,
            paint: Rc::new(|_, _, _, _| {}),
            hit_test: Rc::new(|_, _, _, _, _| None),
            handles: None,
            constrain: None,
            validate_props: None,
            describe: None,
        }
    }

    fn rejects(def: RegisteredDrawingTool, options: DefineDrawingToolOptions, pattern: &str, message: &str) {
        let error = define_drawing_tool(def, options).map(|_| ()).unwrap_err();
        assert!(error.contains(pattern), "{message} ({error})");
    }

    // tests/drawing-tools.mjs, "Registry".
    #[test]
    fn the_built_ins_register_through_the_registry() {
        let ids: Vec<String> = list_drawing_tools().iter().map(|t| t.id.clone()).collect();
        assert_eq!(
            ids,
            [
                "trend_line",
                "horizontal_line",
                "vertical_line",
                "ray",
                "extended_line",
                "measure",
                "fib_retracement",
                "rectangle",
                "text"
            ],
            "the nine built-in kinds register through the same registry, in sidebar order"
        );
        assert_eq!(get_drawing_tool("extended").unwrap().id, "extended_line", "TradingView names resolve through aliases");
        assert_eq!(get_drawing_tool("date_and_price_range").unwrap().id, "measure");
        assert_eq!((anchors_to_commit("trend_line"), anchors_to_commit("text"), anchors_to_commit("cursor")), (2, 1, 0));
        assert_eq!(drawing_tool_defaults("rectangle")["fillBackground"], true, "schema defaults seed new drawings");
        assert_eq!(drawing_tool_defaults("measure")["linestyle"], 2);
        for tool in list_drawing_tools() {
            let copy = RegisteredDrawingTool { id: format!("{}_copy", tool.id), aliases: Vec::new(), ..(*tool).clone() };
            assert_eq!(drawing_tool_problem(&copy, None), "", "built-in {} passes the same validation as host tools", tool.id);
        }
    }

    #[test]
    fn definitions_are_validated() {
        let options = DefineDrawingToolOptions::default();
        rejects(RegisteredDrawingTool { id: "Bad Id".into(), ..valid() }, options, "id must match", "invalid tool ids are rejected");
        rejects(RegisteredDrawingTool { id: "trend_line".into(), ..valid() }, options, "already used by \"trend_line\"", "built-in ids cannot be re-registered");
        rejects(
            RegisteredDrawingTool { aliases: vec!["extended".into()], ..valid() },
            options,
            "already used by \"extended_line\"",
            "aliases cannot shadow an existing alias",
        );
        rejects(RegisteredDrawingTool { id: String::new(), ..valid() }, options, "id must match", "a definition without an id is rejected");
        rejects(
            RegisteredDrawingTool { aliases: vec!["Not An Id".into()], ..valid() },
            options,
            "alias \"Not An Id\" must match",
            "a malformed alias is rejected",
        );
        assert!(list_drawing_tools().iter().all(|t| is_tool_id(&t.id)), "rejected definitions leave nothing behind");
        rejects(RegisteredDrawingTool { anchors: DrawingAnchorSpec::Count(0), ..valid() }, options, "anchors must be", "anchor counts must be positive");
        rejects(
            RegisteredDrawingTool {
                anchors: DrawingAnchorSpec::Path { min: 3, max: Some(2), finish: DrawingAnchorFinish::Either },
                ..valid()
            },
            options,
            "anchors must be",
            "a free-form max below its min is rejected",
        );
        let bad_width = DrawingPropField { default: "2".into(), ..DrawingPropField::line_width("Width", 2.) };
        rejects(
            RegisteredDrawingTool { props: vec![("width".into(), bad_width)], ..valid() },
            options,
            "props.width: default must be a finite number",
            "property defaults must match their field type",
        );
        rejects(RegisteredDrawingTool { title: String::new(), ..valid() }, options, "title must be a non-empty string", "titles are required");
        assert!(remove_drawing_tool("trend_line").unwrap_err().contains("built-in tools cannot be removed"));
    }

    // Icons are inserted as trusted SVG, so every way the HTML parser starts an
    // attribute or element must be caught, not only the whitespace-separated one.
    #[test]
    fn hostile_icons_are_rejected() {
        let hostile = [
            ("a whitespace-separated handler", r#"<svg onload="alert(1)"></svg>"#),
            ("an uppercase handler", "<SVG ONLOAD=alert(1)></SVG>"),
            ("a \"/\"-separated handler on an animation element", "<svg><animate/onbegin=alert(1) attributeName=x dur=1s></svg>"),
            ("a \"/\"-separated handler on a path", r#"<svg><path/onmouseover="alert(1)" d="M1 1"/></svg>"#),
            ("a handler glued to a closing quote", r#"<svg><path d="M1 1"onmouseover="alert(1)"/></svg>"#),
            ("a handler after a non-HTML whitespace character", "<svg><path d=\"M1 1\"\u{b}onmouseover=\"alert(1)\"/></svg>"),
            ("a script element", "<svg><script>x()</script></svg>"),
            ("a style element", "<svg><style>path{fill:url(https://example.com/x)}</style></svg>"),
            ("a style attribute", r#"<svg><path style="fill:red" d="M1 1"/></svg>"#),
            ("a link", r#"<svg><a href="javascript:alert(1)"><path d="M1 1"/></a></svg>"#),
            ("an external use", r#"<svg><use href="https://example.com/sprite.svg#x"/></svg>"#),
            ("an xlink:href", r#"<svg><path xlink:href="https://example.com/x" d="M1 1"/></svg>"#),
            ("a foreignObject", "<svg><foreignObject><img src=x onerror=alert(1)></foreignObject></svg>"),
            (
                "markup hidden in an attribute value for an HTML-parsed title",
                r#"<svg><desc><title><path d="</title><img src=x onerror=alert(1)>"/></title></desc></svg>"#,
            ),
            ("markup inside an attribute value", r#"<svg><g><path d="</g><img src=x onerror=alert(1)>"/></g></svg>"#),
            ("a comment", r#"<svg><!-- x --><path d="M1 1"/></svg>"#),
            ("CDATA", "<svg><![CDATA[<img src=x onerror=alert(1)>]]></svg>"),
            ("an external url() paint", r#"<svg><path fill="url(https://example.com/x.svg#g)" d="M1 1"/></svg>"#),
            ("an entity-encoded url()", r#"<svg><path fill="u&#114;l(https://example.com/x)" d="M1 1"/></svg>"#),
            ("a CSS-escaped url()", r#"<svg><path fill="u\72l(https://example.com/x)" d="M1 1"/></svg>"#),
            ("markup outside the svg", "<svg></svg><img src=x onerror=alert(1)><svg></svg>"),
            ("no svg root", r#"<path d="M1 1"/>"#),
        ];
        for (name, icon) in hostile {
            let def = RegisteredDrawingTool { id: "probe_icon".into(), icon: icon.into(), ..valid() };
            rejects(def, DefineDrawingToolOptions::default(), "icon ", &format!("icons with {name} are rejected"));
        }
        assert!(get_drawing_tool("probe_icon").is_none(), "no hostile icon was registered");
        let fine = concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">"#,
            r##"<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#2962ff"/></linearGradient></defs>"##,
            r#"<g transform='translate(1 1)'><circle cx=9 cy=9 r=3 fill="url(#g)"/><rect x="2" y="2" width="4" height="4" rx="1"/></g></svg>"#,
        );
        assert_eq!(drawing_icon_problem(fine), "", "a static icon with gradients, groups, single-quoted and unquoted values is accepted");
        for tool in list_drawing_tools() {
            assert_eq!(drawing_icon_problem(&tool.icon), "", "the built-in {} icon is static", tool.id);
        }
    }

    #[test]
    fn host_tools_register_replace_and_remove() {
        let changes = Rc::new(Cell::new(0));
        let heard = Rc::clone(&changes);
        let unsubscribe = on_drawing_tools_changed(move || heard.set(heard.get() + 1));
        let definition = valid();
        let probe = define_drawing_tool(definition.clone(), DefineDrawingToolOptions::default()).unwrap();
        let again = define_drawing_tool(definition, DefineDrawingToolOptions::default()).unwrap();
        assert!(Rc::ptr_eq(&probe, &again) && changes.get() == 1, "registering the same definition twice is an idempotent no-op");
        assert!(remove_drawing_tool("probe_tool").unwrap() && get_drawing_tool("probe_tool").is_none() && changes.get() == 2);
        assert!(!remove_drawing_tool("probe_tool").unwrap(), "removing an unknown tool is false");
        unsubscribe();

        // validate_props() and describe() are in the contract but not called yet: registration says so.
        take_drawing_tool_warnings();
        let hooks = RegisteredDrawingTool {
            id: "probe_hooks".into(),
            validate_props: Some(Rc::new(|_| Vec::<DrawingPropIssue>::new())),
            describe: Some(Rc::new(|_, _| "Probe".into())),
            ..valid()
        };
        define_drawing_tool(hooks, DefineDrawingToolOptions::default()).unwrap();
        let heard = take_drawing_tool_warnings();
        assert!(
            heard.len() == 2
                && heard.iter().any(|w| w.contains("defineDrawingTool(\"probe_hooks\"): validateProps() is not called yet"))
                && heard.iter().any(|w| w.contains("defineDrawingTool(\"probe_hooks\"): describe() is not called yet")),
            "a tool defining validate_props() or describe() is warned: {heard:?}"
        );
        let same = (*get_drawing_tool("probe_hooks").unwrap()).clone();
        define_drawing_tool(same, DefineDrawingToolOptions::default()).unwrap();
        assert!(take_drawing_tool_warnings().is_empty(), "re-registering the same definition does not warn again");
        remove_drawing_tool("probe_hooks").unwrap();

        // Development reloads re-run a module and build a new definition with new functions.
        let first = define_drawing_tool(
            RegisteredDrawingTool { id: "probe_reload".into(), aliases: vec!["probe_reload_alias".into()], ..valid() },
            DefineDrawingToolOptions::default(),
        )
        .unwrap();
        let equal = define_drawing_tool((*first).clone(), DefineDrawingToolOptions::default()).unwrap();
        assert!(Rc::ptr_eq(&equal, &first), "an equal definition (same field values) is a no-op");
        let error = define_drawing_tool(RegisteredDrawingTool { id: "probe_reload".into(), ..valid() }, DefineDrawingToolOptions::default())
            .unwrap_err();
        assert!(error.contains("already used by \"probe_reload\"") && error.contains("pass { replace: true }"), "{error}");
        let heard = Rc::new(Cell::new(0));
        let count = Rc::clone(&heard);
        let stop = on_drawing_tools_changed(move || count.set(count.get() + 1));
        let position = list_drawing_tools().iter().position(|t| t.id == "probe_reload");
        let replace = DefineDrawingToolOptions { replace: true };
        let reloaded =
            define_drawing_tool(RegisteredDrawingTool { id: "probe_reload".into(), title: "Probe v2".into(), ..valid() }, replace).unwrap();
        assert!(
            Rc::ptr_eq(&get_drawing_tool("probe_reload").unwrap(), &reloaded)
                && reloaded.title == "Probe v2"
                && heard.get() == 1
                && list_drawing_tools().iter().position(|t| t.id == "probe_reload") == position,
            "{{ replace: true }} swaps in the new definition in place and notifies listeners"
        );
        assert!(get_drawing_tool("probe_reload_alias").is_none(), "aliases of the replaced definition are released");
        rejects(RegisteredDrawingTool { id: "trend_line".into(), ..valid() }, replace, "built-in tools cannot be replaced", "built-ins stay");
        rejects(
            RegisteredDrawingTool { id: "probe_reload".into(), aliases: vec!["extended".into()], ..valid() },
            replace,
            "already used by \"extended_line\"",
            "a replacement still cannot take another tool's alias",
        );
        stop();
        remove_drawing_tool("probe_reload").unwrap();

        let path = RegisteredDrawingTool {
            id: "probe_path".into(),
            anchors: DrawingAnchorSpec::Path { min: 2, max: None, finish: DrawingAnchorFinish::DoubleClick },
            ..valid()
        };
        define_drawing_tool(path, DefineDrawingToolOptions::default()).unwrap();
        assert_eq!(anchors_to_commit("probe_path"), usize::MAX, "free-form tools collect anchors until their finish gesture");
        remove_drawing_tool("probe_path").unwrap();
    }

    #[test]
    fn select_and_levels_fields_check_their_defaults() {
        use crate::drawings::types::DrawingSelectOption;
        let options = vec![DrawingSelectOption { value: "a".into(), title: "A".into() }];
        let select = |default: &str| DrawingPropField {
            field_type: DrawingPropFieldType::Select { options: options.clone() },
            title: "Pick".into(),
            default: default.into(),
            group: None,
            description: None,
        };
        assert_eq!(field_problem(&select("a")), "");
        assert_eq!(field_problem(&select("b")), "default must be one of its options");
        assert_eq!(field_problem(&DrawingPropField::line_style("Style", 7)), "default must be a line style 0-4");
        let levels = DrawingPropField { default: serde_json::json!([{ "value": "x" }]), ..DrawingPropField::levels("L", &[]) };
        assert_eq!(field_problem(&levels), "default must be an array of { value } levels");
    }
}
