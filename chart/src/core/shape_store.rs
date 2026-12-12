//! Port of raze-charts `src/core/ShapeStore.ts`.
//!
//! Stores chart shapes. Programmatic lines from the app use `horizontal_line`;
//! user drawings (left toolbar) add trend_line / fib / rectangle / text.
//! The engine reads `list()` (z order, bottom first) to render; hit-test / drag
//! mutates points and fires drawing_event.
//!
//! The store is the runtime gate for createShape/createMultipointShape: kinds
//! are validated against a [`ShapeKindCatalog`] (built-ins plus TradingView
//! aliases by default; the drawing-tool registry plugs in its own), points must
//! be finite, match the kind's anchor count and carry a price unless the kind is
//! time-only, and millisecond timestamps are converted to seconds with a
//! warning. Nothing is accepted that would be saved but never painted, or
//! painted somewhere the host did not ask for.
//!
//! The store does not hold the context or the history: the methods that fire
//! events or record undo steps take `ctx: &mut ChartContext` and
//! `commands: &mut CommandStack<T>`, where `T` is the [`ShapeStoreHost`] the
//! steps mutate (the chart). The TypeScript's `drawingEvent.fire(id, type)` is
//! `ctx.emit(ChartEvent::Drawing { id, event })`, its console warnings are
//! kept for the host ([`ShapeStore::take_warnings`]), and the
//! `getShapeById` adapter's methods are store methods taking the id.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::core::command_stack::{CommandStack, FnCommand};
use crate::core::context::{ChartContext, ChartEvent};
use crate::core::ids::{IdNamespace, NextIdOptions};
use crate::drawings::registry::list_drawing_tools;
use crate::drawings::types::{string_enum, BuiltinDrawingToolId, DrawingAnchorFinish, DrawingAnchorSpec};
use crate::types::ShapePoint;
use crate::util::format::{js_number_to_string, js_round};

/// A drawing's id.
pub type EntityId = String;

/// Canonical drawing kind: a built-in or a registered custom tool id.
pub type ShapeKind = String;

/// Drawing properties (`overrides`, and `setProperties`' bag): a JSON object.
pub type ShapeProperties = serde_json::Map<String, serde_json::Value>;

string_enum! {
    /// End of the stack a drawing was sent to.
    ShapeZOrder {
        Top = "top",
        Bottom = "bottom",
    }
}

string_enum! {
    /// What a `drawing_event` reports.
    DrawingEventType {
        Click = "click",
        Move = "move",
        Remove = "remove",
        Hide = "hide",
        Show = "show",
        Create = "create",
        PointsChanged = "points_changed",
        PropertiesChanged = "properties_changed",
    }
}

string_enum! {
    /// Stable machine-readable codes carried by [`ShapeError`].
    ShapeErrorCode {
        /// `shape` is not a supported kind or alias.
        Kind = "E_SHAPE_KIND",
        /// Points are missing, not finite, or fewer than the kind needs.
        Points = "E_SHAPE_POINTS",
        /// Another option (text, zOrder, a property) has the wrong type.
        Option = "E_SHAPE_OPTION",
        /// No drawing has the requested id (never created, or removed).
        NotFound = "E_SHAPE_NOT_FOUND",
    }
}

string_enum! {
    /// Where [`ShapeStore::reorder`] moves a drawing.
    ZOrderPosition {
        Front = "front",
        Back = "back",
        Forward = "forward",
        Backward = "backward",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredShape {
    pub id: EntityId,
    /// Canonical kind (aliases are resolved on create/load). A loaded layout may carry an unregistered custom id.
    pub shape: ShapeKind,
    pub points: Vec<ShapePoint>,
    pub text: String,
    pub lock: bool,
    pub disable_selection: bool,
    /// Omitted by older consumers; defaults to false when a shape is created or loaded.
    #[serde(default)]
    pub disable_save: bool,
    pub disable_undo: bool,
    pub show_in_objects_tree: bool,
    pub hidden: bool,
    /// Integer paint order: larger paints later (on top) and hit-tests first. Authoritative.
    pub z: i64,
    /// End of the stack the drawing was last sent to (createShape's `zOrder`,
    /// bringToFront, sendToBack). Kept for layout snapshots and older readers;
    /// `z` decides the actual order.
    pub z_order: ShapeZOrder,
    pub overrides: ShapeProperties,
}

/// A shape entering the store from a snapshot: `shape` may be an alias and `z` may be absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeRestoreInput {
    pub id: EntityId,
    pub shape: String,
    pub points: Vec<ShapePoint>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub lock: bool,
    #[serde(default)]
    pub disable_selection: bool,
    #[serde(default)]
    pub disable_save: bool,
    #[serde(default)]
    pub disable_undo: bool,
    #[serde(default = "default_true")]
    pub show_in_objects_tree: bool,
    #[serde(default)]
    pub hidden: bool,
    /// Absent in version-1 layouts: the shape is stacked on top, so loading in saved order keeps the order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
    #[serde(default = "default_top")]
    pub z_order: ShapeZOrder,
    #[serde(default)]
    pub overrides: ShapeProperties,
}

fn default_true() -> bool {
    true
}

fn default_top() -> ShapeZOrder {
    ShapeZOrder::Top
}

impl From<StoredShape> for ShapeRestoreInput {
    fn from(s: StoredShape) -> ShapeRestoreInput {
        ShapeRestoreInput {
            id: s.id,
            shape: s.shape,
            points: s.points,
            text: s.text,
            lock: s.lock,
            disable_selection: s.disable_selection,
            disable_save: s.disable_save,
            disable_undo: s.disable_undo,
            show_in_objects_tree: s.show_in_objects_tree,
            hidden: s.hidden,
            z: Some(s.z as f64),
            z_order: s.z_order,
            overrides: s.overrides,
        }
    }
}

impl From<&StoredShape> for ShapeRestoreInput {
    fn from(s: &StoredShape) -> ShapeRestoreInput {
        ShapeRestoreInput::from(s.clone())
    }
}

/// Options accepted by the store: like CreateShapeOptions, but `shape` is any
/// string, checked at runtime.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShapeCreateInput {
    /// Drawing kind; defaults to `horizontal_line`.
    pub shape: Option<String>,
    pub text: Option<String>,
    pub lock: Option<bool>,
    pub disable_selection: Option<bool>,
    /// Keep the live drawing out of save() layout snapshots.
    pub disable_save: Option<bool>,
    /// Do not add this drawing's creation to undo history; later edits/removal remain undoable.
    pub disable_undo: Option<bool>,
    pub show_in_objects_tree: Option<bool>,
    /// Place the new drawing above (default) or below every existing drawing.
    pub z_order: Option<ShapeZOrder>,
    pub overrides: Option<ShapeProperties>,
}

/// Which z-order moves would change a drawing's position (mirrors TradingView).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableZOrderOperations {
    pub bring_forward_enabled: bool,
    pub bring_to_front_enabled: bool,
    pub send_backward_enabled: bool,
    pub send_to_back_enabled: bool,
}

// ── Errors ──────────────────────────────────────────────────────────────────

/// Typed error for rejected shape calls; `code` is stable, the message carries guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeError {
    pub code: ShapeErrorCode,
    /// `[raze-charts:<code>] <guidance>`, as the TypeScript's `Error.message`.
    pub message: String,
    /// Canonical kinds accepted by the store, for `E_SHAPE_KIND`.
    pub supported: Vec<String>,
}

impl ShapeError {
    pub fn new(code: ShapeErrorCode, message: &str) -> ShapeError {
        ShapeError::with_supported(code, message, Vec::new())
    }

    pub fn with_supported(code: ShapeErrorCode, message: &str, supported: Vec<String>) -> ShapeError {
        ShapeError { code, message: format!("[raze-charts:{}] {message}", code.as_str()), supported }
    }
}

impl std::fmt::Display for ShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ShapeError {}

// ── Kind catalog ────────────────────────────────────────────────────────────

/// What the store needs to know about one drawing kind.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeKindInfo {
    /// Canonical id stored in snapshots.
    pub id: String,
    /// Anchor count, as declared by the drawing tool: the store enforces its minimum and maximum.
    pub anchors: DrawingAnchorSpec,
    /// Whether every point must carry a finite price. Treated as true unless
    /// it is `Some(false)`: a price-anchored drawing given a point without a
    /// price would paint at the bottom edge of the pane. Only time-only kinds
    /// (`vertical_line`) opt out.
    pub requires_price: Option<bool>,
}

/// Resolves shape names for the store. Built-ins and TradingView aliases by
/// default; the drawing-tool registry supplies one that also knows host tools.
/// Lookups are live, so tools registered after the store exists are accepted.
pub trait ShapeKindCatalog {
    /// Kind info for a canonical id or an alias; `None` when unsupported.
    fn resolve(&self, name: &str) -> Option<ShapeKindInfo>;
    /// Canonical ids, in display order, for error messages.
    fn kinds(&self) -> Vec<String>;
}

/// Minimal tool description a catalog is built from (a drawing tool definition satisfies it).
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeToolDescriptor {
    pub id: String,
    pub anchors: DrawingAnchorSpec,
    pub aliases: Vec<String>,
    /// Set to `Some(false)` for a time-only tool whose points may omit the
    /// price. Omitted, every point needs a price (built-in ids keep their own
    /// rule).
    pub requires_price: Option<bool>,
}

/// One built-in kind (`ShapeToolDescriptor & { id: BuiltinShapeName }`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuiltinShapeTool {
    pub id: BuiltinDrawingToolId,
    pub anchors: DrawingAnchorSpec,
    pub aliases: &'static [&'static str],
    pub requires_price: Option<bool>,
}

impl BuiltinShapeTool {
    pub fn descriptor(&self) -> ShapeToolDescriptor {
        ShapeToolDescriptor {
            id: self.id.as_str().to_string(),
            anchors: self.anchors,
            aliases: self.aliases.iter().map(|a| a.to_string()).collect(),
            requires_price: self.requires_price,
        }
    }
}

const fn builtin(id: BuiltinDrawingToolId, anchors: usize) -> BuiltinShapeTool {
    BuiltinShapeTool { id, anchors: DrawingAnchorSpec::Count(anchors), aliases: &[], requires_price: None }
}

/// Built-in kinds with their anchor counts, in sidebar order. Every kind but vertical_line is price-anchored.
pub const BUILTIN_SHAPE_TOOLS: &[BuiltinShapeTool] = &[
    builtin(BuiltinDrawingToolId::TrendLine, 2),
    builtin(BuiltinDrawingToolId::HorizontalLine, 1),
    BuiltinShapeTool { requires_price: Some(false), ..builtin(BuiltinDrawingToolId::VerticalLine, 1) },
    builtin(BuiltinDrawingToolId::Ray, 2),
    BuiltinShapeTool { aliases: &["extended"], ..builtin(BuiltinDrawingToolId::ExtendedLine, 2) },
    BuiltinShapeTool { aliases: &["date_and_price_range"], ..builtin(BuiltinDrawingToolId::Measure, 2) },
    builtin(BuiltinDrawingToolId::FibRetracement, 2),
    builtin(BuiltinDrawingToolId::Rectangle, 2),
    builtin(BuiltinDrawingToolId::Text, 1),
];

/// TradingView names mapped onto built-in kinds.
pub const SHAPE_NAME_ALIASES: &[(&str, BuiltinDrawingToolId)] =
    &[("extended", BuiltinDrawingToolId::ExtendedLine), ("date_and_price_range", BuiltinDrawingToolId::Measure)];

/// Built-in ids whose points may omit the price. Kept by id so a catalog built
/// from tool definitions that do not declare `requires_price` (the drawing-tool
/// registry) still accepts a time-only vertical line.
fn time_only_builtin(id: &str) -> bool {
    BUILTIN_SHAPE_TOOLS.iter().any(|tool| tool.requires_price == Some(false) && tool.id.as_str() == id)
}

/// A tool list indexed by canonical id and alias.
struct ToolIndex {
    by_name: HashMap<String, ShapeKindInfo>,
    kinds: Vec<String>,
}

/// Index a tool list by canonical id and alias; aliases never shadow a canonical id.
fn index_tools(tools: impl IntoIterator<Item = ShapeToolDescriptor>) -> ToolIndex {
    let mut by_name: HashMap<String, ShapeKindInfo> = HashMap::new();
    // A Map keeps the first insertion's position when a later entry wins.
    let mut kinds: Vec<String> = Vec::new();
    let mut aliases: Vec<(String, ShapeKindInfo)> = Vec::new();
    for tool in tools {
        let requires_price = Some(tool.requires_price.unwrap_or(!time_only_builtin(&tool.id)));
        let info = ShapeKindInfo { id: tool.id.clone(), anchors: tool.anchors, requires_price };
        if by_name.insert(tool.id.clone(), info.clone()).is_none() {
            kinds.push(tool.id.clone());
        }
        for alias in tool.aliases {
            match aliases.iter_mut().find(|(name, _)| *name == alias) {
                Some(entry) => entry.1 = info.clone(),
                None => aliases.push((alias, info.clone())),
            }
        }
    }
    for (alias, info) in aliases {
        by_name.entry(alias).or_insert(info);
    }
    ToolIndex { by_name, kinds }
}

/// A live catalog over a tool list (read on every lookup); later entries win.
struct LiveShapeKindCatalog {
    tools: Box<dyn Fn() -> Vec<ShapeToolDescriptor>>,
}

impl ShapeKindCatalog for LiveShapeKindCatalog {
    fn resolve(&self, name: &str) -> Option<ShapeKindInfo> {
        index_tools((self.tools)()).by_name.remove(name)
    }

    fn kinds(&self) -> Vec<String> {
        index_tools((self.tools)()).kinds
    }
}

/// A live catalog over a tool list (read on every lookup); later entries win.
pub fn create_shape_kind_catalog(tools: impl Fn() -> Vec<ShapeToolDescriptor> + 'static) -> Rc<dyn ShapeKindCatalog> {
    Rc::new(LiveShapeKindCatalog { tools: Box::new(tools) })
}

/// The built-in catalog, indexed once.
struct BuiltinShapeCatalog(ToolIndex);

impl ShapeKindCatalog for BuiltinShapeCatalog {
    fn resolve(&self, name: &str) -> Option<ShapeKindInfo> {
        self.0.by_name.get(name).cloned()
    }

    fn kinds(&self) -> Vec<String> {
        self.0.kinds.clone()
    }
}

/// Built-in kinds plus TradingView aliases only (indexed once; built-ins never change).
pub fn builtin_shape_catalog() -> Rc<dyn ShapeKindCatalog> {
    Rc::new(BuiltinShapeCatalog(index_tools(BUILTIN_SHAPE_TOOLS.iter().map(BuiltinShapeTool::descriptor))))
}

/// The default catalog: every tool in the drawing-tool registry (the
/// built-ins, their TradingView aliases and host tools from
/// `define_drawing_tool()`), read live so tools registered after a store
/// exists are accepted.
pub fn registry_shape_catalog() -> Rc<dyn ShapeKindCatalog> {
    create_shape_kind_catalog(|| {
        list_drawing_tools()
            .iter()
            .map(|tool| ShapeToolDescriptor {
                id: tool.id.clone(),
                anchors: tool.anchors,
                aliases: tool.aliases.clone(),
                requires_price: None,
            })
            .collect()
    })
}

// ── Validation helpers ──────────────────────────────────────────────────────

/// Unix seconds past this are year 5138+; such values are millisecond timestamps.
const MILLISECOND_THRESHOLD: f64 = 1e11;

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.;

fn min_anchor_count(spec: DrawingAnchorSpec) -> usize {
    match spec {
        DrawingAnchorSpec::Count(n) => n,
        DrawingAnchorSpec::Path { min, .. } => min,
    }
}

/// Most points a kind takes: its fixed count, or a free-form tool's `max` (unbounded when absent).
fn max_anchor_count(spec: DrawingAnchorSpec) -> usize {
    match spec {
        DrawingAnchorSpec::Count(n) => n,
        DrawingAnchorSpec::Path { max, .. } => max.unwrap_or(usize::MAX),
    }
}

/// Kind info for a loaded drawing whose kind is not registered: kept as-is, so no count or price rule applies.
fn unknown_kind(id: &str) -> ShapeKindInfo {
    ShapeKindInfo {
        id: id.to_string(),
        anchors: DrawingAnchorSpec::Path { min: 1, max: None, finish: DrawingAnchorFinish::Either },
        requires_price: Some(false),
    }
}

/// JavaScript's `typeof` of a JSON value, for error messages.
fn type_of(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => "object",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
    }
}

fn same_shape(a: &StoredShape, b: &StoredShape) -> bool {
    if a.shape != b.shape
        || a.text != b.text
        || a.lock != b.lock
        || a.disable_selection != b.disable_selection
        || a.disable_save != b.disable_save
        || a.disable_undo != b.disable_undo
        || a.show_in_objects_tree != b.show_in_objects_tree
        || a.hidden != b.hidden
        || a.z != b.z
        || a.z_order != b.z_order
        || a.points.len() != b.points.len()
    {
        return false;
    }
    for (left, right) in a.points.iter().zip(&b.points) {
        // `!==` on numbers: NaN never equals itself.
        if left.time != right.time || left.price != right.price {
            return false;
        }
    }
    a.overrides.len() == b.overrides.len() && a.overrides.iter().all(|(key, value)| b.overrides.get(key) == Some(value))
}

/// What a shape undo step mutates: the store, the chart's context and its
/// history, borrowed apart (the chart, or a test host).
pub trait ShapeStoreHost: Sized + 'static {
    fn shape_parts(&mut self) -> (&mut ShapeStore, &mut ChartContext, &mut CommandStack<Self>);
}

impl ShapeStoreHost for crate::chart::Chart {
    fn shape_parts(&mut self) -> (&mut ShapeStore, &mut ChartContext, &mut CommandStack<Self>) {
        (&mut self.shapes, &mut self.context, &mut self.commands)
    }
}

fn fire(ctx: &ChartContext, id: &str, event: DrawingEventType) {
    ctx.emit(ChartEvent::Drawing { id: id.to_string(), event: event.as_str().to_string() });
}

pub struct ShapeStore {
    /// In insertion order (the TypeScript's Map).
    shapes: Vec<StoredShape>,
    /// Warnings already printed, so a loop of bad calls logs each problem once.
    warned: HashSet<String>,
    /// The warnings the TypeScript printed on the console, for the host to show.
    warnings: Vec<String>,
    /// Accepted kinds; the drawing-tool registry passes a catalog that includes host tools.
    pub catalog: Rc<dyn ShapeKindCatalog>,
}

impl std::fmt::Debug for ShapeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShapeStore").field("shapes", &self.shapes).field("warned", &self.warned).finish_non_exhaustive()
    }
}

impl Default for ShapeStore {
    fn default() -> ShapeStore {
        ShapeStore::new()
    }
}

impl ShapeStore {
    /// A store over the drawing-tool registry (the TypeScript constructor's default catalog).
    pub fn new() -> ShapeStore {
        ShapeStore::with_catalog(registry_shape_catalog())
    }

    /// A store accepting the kinds of `catalog`.
    pub fn with_catalog(catalog: Rc<dyn ShapeKindCatalog>) -> ShapeStore {
        ShapeStore { shapes: Vec::new(), warned: HashSet::new(), warnings: Vec::new(), catalog }
    }

    /// The console warnings since the last call, in order.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.shapes.iter().position(|s| s.id == id)
    }

    pub fn create<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        point: ShapePoint,
        options: &ShapeCreateInput,
    ) -> Result<EntityId, ShapeError> {
        self.create_points(ctx, commands, &[point], options)
    }

    /// Validate and add a drawing. Fails with a ShapeError (and warns once,
    /// so a fire-and-forget call is never silent) when the kind is
    /// unsupported, the points are unusable, or an option has the wrong type.
    pub fn create_points<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        points: &[ShapePoint],
        options: &ShapeCreateInput,
    ) -> Result<EntityId, ShapeError> {
        let checked = self
            .resolve_kind(options.shape.as_deref().unwrap_or("horizontal_line"))
            .and_then(|kind| Ok((self.normalize_points(points, &kind, "createShape")?, kind)));
        let (normalized, kind) = match checked {
            Ok(ok) => ok,
            Err(error) => {
                self.warn_once(&error.message.clone(), &error.message);
                return Err(error);
            }
        };
        let shapes = &self.shapes;
        let is_taken = |candidate: &str| shapes.iter().any(|s| s.id == candidate);
        let id = ctx
            .ids
            .next(IdNamespace::Shape, NextIdOptions { label: None, is_taken: Some(&is_taken) })
            .map_err(|e| ShapeError::new(ShapeErrorCode::Option, &e))?;
        let bottom = options.z_order == Some(ShapeZOrder::Bottom);
        let stored = StoredShape {
            id: id.clone(),
            shape: kind.id,
            points: normalized,
            text: options.text.clone().unwrap_or_default(),
            lock: options.lock.unwrap_or(false),
            disable_selection: options.disable_selection.unwrap_or(false),
            disable_save: options.disable_save.unwrap_or(false),
            disable_undo: options.disable_undo.unwrap_or(false),
            show_in_objects_tree: options.show_in_objects_tree != Some(false),
            hidden: false,
            z: if bottom { self.min_z() - 1 } else { self.max_z() + 1 },
            z_order: if bottom { ShapeZOrder::Bottom } else { ShapeZOrder::Top },
            overrides: options.overrides.clone().unwrap_or_default(),
        };
        let snapshot = stored.clone();
        self.shapes.push(stored);
        ctx.request_paint();
        fire(ctx, &id, DrawingEventType::Create);
        if !snapshot.disable_undo {
            let undo_id = id.clone();
            commands.push(Box::new(FnCommand::new(
                move |host: &mut T| {
                    let (store, ctx, commands) = host.shape_parts();
                    store.remove(ctx, commands, &undo_id);
                    Ok(())
                },
                move |host: &mut T| {
                    let (store, ctx, _) = host.shape_parts();
                    store.restore(ctx, (&snapshot).into(), None, None);
                    Ok(())
                },
            )));
        }
        Ok(id)
    }

    pub fn remove<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>, id: &str) {
        let Some(index) = self.position(id) else { return };
        let snapshot = self.shapes.remove(index);
        if ctx.selected_shape_id.as_deref() == Some(id) {
            ctx.selected_shape_id = None;
        }
        fire(ctx, id, DrawingEventType::Remove);
        ctx.request_paint();
        let redo_id = id.to_string();
        commands.push(Box::new(FnCommand::new(
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                store.restore(ctx, (&snapshot).into(), Some(index), None);
                Ok(())
            },
            move |host: &mut T| {
                let (store, ctx, commands) = host.shape_parts();
                store.remove(ctx, commands, &redo_id);
                Ok(())
            },
        )));
    }

    pub fn remove_all<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>) {
        if self.shapes.is_empty() {
            return;
        }
        let snapshots: Vec<(StoredShape, usize)> =
            std::mem::take(&mut self.shapes).into_iter().enumerate().map(|(index, shape)| (shape, index)).collect();
        ctx.selected_shape_id = None;
        for (shape, _) in &snapshots {
            fire(ctx, &shape.id, DrawingEventType::Remove);
        }
        ctx.request_paint();
        let snapshots = Rc::new(snapshots);
        let redo = Rc::clone(&snapshots);
        commands.push(Box::new(FnCommand::new(
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                for (shape, index) in snapshots.iter() {
                    store.restore(ctx, shape.into(), Some(*index), None);
                }
                Ok(())
            },
            move |host: &mut T| {
                let (store, ctx, commands) = host.shape_parts();
                for (shape, _) in redo.iter() {
                    store.remove(ctx, commands, &shape.id);
                }
                Ok(())
            },
        )));
    }

    pub fn get(&self, id: &str) -> Option<&StoredShape> {
        self.shapes.iter().find(|s| s.id == id)
    }

    /// The live drawing, for an in-place UI gesture between
    /// [`capture`](ShapeStore::capture) and [`commit_update`](ShapeStore::commit_update).
    pub fn get_mut(&mut self, id: &str) -> Option<&mut StoredShape> {
        self.shapes.iter_mut().find(|s| s.id == id)
    }

    /// Every drawing in paint order: ascending z, insertion order among equal z.
    pub fn list(&self) -> Vec<&StoredShape> {
        let mut out: Vec<&StoredShape> = self.shapes.iter().collect();
        // A stable sort, as Array.prototype.sort.
        out.sort_by_key(|s| s.z);
        out
    }

    /// Put a shape back (undo/redo, gesture cancel, layout load). Aliases are
    /// resolved; an unknown kind is kept (so a later save does not lose it)
    /// with a warning. A shape without `z` is stacked on top.
    pub fn restore(
        &mut self,
        ctx: &mut ChartContext,
        shape: ShapeRestoreInput,
        index: Option<usize>,
        event: Option<DrawingEventType>,
    ) {
        let current_z = self.get(&shape.id).map(|s| s.z);
        let existed = current_z.is_some();
        ctx.ids.reserve(IdNamespace::Shape, &shape.id);
        let kind = self.catalog.resolve(&shape.shape);
        if kind.is_none() {
            let message = format!(
                "[raze-charts] drawing {} uses the unsupported kind \"{}\"; it is kept for saving but not painted. {}",
                shape.id,
                shape.shape,
                self.supported_text()
            );
            self.warn_once(&format!("restore:{}", shape.shape), &message);
        }
        let z = match shape.z {
            Some(z) if z.fract() == 0. && z.abs() <= MAX_SAFE_INTEGER => z as i64,
            _ => current_z.unwrap_or_else(|| self.max_z() + 1),
        };
        let restored = StoredShape {
            id: shape.id.clone(),
            shape: kind.map_or(shape.shape, |k| k.id),
            points: shape.points,
            text: shape.text,
            lock: shape.lock,
            disable_selection: shape.disable_selection,
            disable_save: shape.disable_save,
            disable_undo: shape.disable_undo,
            show_in_objects_tree: shape.show_in_objects_tree,
            hidden: shape.hidden,
            z,
            z_order: shape.z_order,
            overrides: shape.overrides,
        };
        match (self.position(&shape.id), index) {
            (Some(at), _) => self.shapes[at] = restored,
            (None, Some(index)) if index < self.shapes.len() => self.shapes.insert(index, restored),
            (None, _) => self.shapes.push(restored),
        }
        ctx.request_paint();
        let event = event.unwrap_or(if existed { DrawingEventType::PointsChanged } else { DrawingEventType::Create });
        fire(ctx, &shape.id, event);
    }

    /// Capture state before an in-place UI gesture, then commit it once.
    pub fn capture(&self, id: &str) -> Option<StoredShape> {
        self.get(id).cloned()
    }

    pub fn commit_update<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        before: Option<StoredShape>,
    ) {
        let (Some(before), Some(index)) = (before, self.position(id)) else { return };
        let after = self.shapes[index].clone();
        if same_shape(&before, &after) {
            return;
        }
        let forward = if before.hidden != after.hidden {
            if after.hidden {
                DrawingEventType::Hide
            } else {
                DrawingEventType::Show
            }
        } else if before.points.iter().enumerate().any(|(i, point)| {
            after.points.get(i).is_none_or(|next| point.time != next.time || point.price != next.price)
        }) || before.points.len() != after.points.len()
        {
            DrawingEventType::PointsChanged
        } else {
            DrawingEventType::PropertiesChanged
        };
        let reverse = match forward {
            DrawingEventType::Hide => DrawingEventType::Show,
            DrawingEventType::Show => DrawingEventType::Hide,
            other => other,
        };
        fire(ctx, id, forward);
        commands.push(Box::new(FnCommand::new(
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                store.restore(ctx, (&before).into(), Some(index), Some(reverse));
                Ok(())
            },
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                store.restore(ctx, (&after).into(), Some(index), Some(forward));
                Ok(())
            },
        )));
    }

    pub fn set_hidden<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        hidden: bool,
    ) {
        let Some(shape) = self.get_mut(id) else { return };
        if shape.hidden == hidden {
            return;
        }
        let before = shape.clone();
        shape.hidden = hidden;
        ctx.request_paint();
        self.commit_update(ctx, commands, id, Some(before));
    }

    pub fn snapshot(&self) -> Vec<StoredShape> {
        self.list().into_iter().cloned().collect()
    }

    // ── Z order ───────────────────────────────────────────────────────────────

    /// Which z-order moves would change `id`'s position.
    pub fn available_z_order_operations(&self, id: &str) -> Result<AvailableZOrderOperations, ShapeError> {
        let order = self.list();
        let index = order.iter().position(|s| s.id == id).ok_or_else(|| self.not_found(id))?;
        let can_rise = index + 1 < order.len();
        let can_sink = index > 0;
        Ok(AvailableZOrderOperations {
            bring_forward_enabled: can_rise,
            bring_to_front_enabled: can_rise,
            send_backward_enabled: can_sink,
            send_to_back_enabled: can_sink,
        })
    }

    /// Move `id` to `position` in paint order (`front`, `back`, or one step
    /// `forward`/`backward`). One undo step and one properties_changed event per
    /// drawing whose z changed; a move that changes nothing records nothing.
    pub fn reorder<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        position: ZOrderPosition,
    ) -> Result<(), ShapeError> {
        if self.position(id).is_none() {
            return Err(self.not_found(id));
        }
        // The paint order as store positions.
        let mut order: Vec<usize> = (0..self.shapes.len()).collect();
        order.sort_by_key(|&i| self.shapes[i].z);
        let shape = self.position(id).expect("checked above");
        let from = order.iter().position(|&i| i == shape).expect("in the order");
        let last = order.len() - 1;
        let to = match position {
            ZOrderPosition::Front => last,
            ZOrderPosition::Back => 0,
            ZOrderPosition::Forward => last.min(from + 1),
            ZOrderPosition::Backward => from.saturating_sub(1),
        };
        if to == from {
            return Ok(());
        }
        order.remove(from);
        order.insert(to, shape);

        // Snapshots before the first change of each drawing, in change order.
        let mut before: Vec<StoredShape> = Vec::new();
        let assign = |shapes: &mut Vec<StoredShape>, before: &mut Vec<StoredShape>, target: usize, z: i64| {
            if shapes[target].z == z {
                return;
            }
            if !before.iter().any(|b| b.id == shapes[target].id) {
                before.push(shapes[target].clone());
            }
            shapes[target].z = z;
        };
        let below = to.checked_sub(1).map(|i| order[i]);
        let above = order.get(to + 1).copied();
        match (below, above) {
            (Some(below), None) => {
                let z = self.shapes[below].z + 1;
                assign(&mut self.shapes, &mut before, shape, z);
            }
            (None, Some(above)) => {
                let z = self.shapes[above].z - 1;
                assign(&mut self.shapes, &mut before, shape, z);
            }
            (Some(below), Some(above)) if self.shapes[above].z - self.shapes[below].z >= 2 => {
                let z = self.shapes[below].z + 1;
                assign(&mut self.shapes, &mut before, shape, z);
            }
            _ => {
                // No integer gap: renumber the stack.
                for (index, &target) in order.iter().enumerate() {
                    assign(&mut self.shapes, &mut before, target, index as i64);
                }
            }
        }
        if matches!(position, ZOrderPosition::Front | ZOrderPosition::Back) {
            let z_order = if position == ZOrderPosition::Front { ShapeZOrder::Top } else { ShapeZOrder::Bottom };
            if self.shapes[shape].z_order != z_order {
                if !before.iter().any(|b| b.id == self.shapes[shape].id) {
                    before.push(self.shapes[shape].clone());
                }
                self.shapes[shape].z_order = z_order;
            }
        }
        self.commit_many(ctx, commands, before);
        Ok(())
    }

    /// Commit several in-place edits as one undo step, firing properties_changed for each.
    fn commit_many<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        before: Vec<StoredShape>,
    ) {
        if before.is_empty() {
            return;
        }
        let pairs: Vec<(StoredShape, StoredShape)> = before
            .into_iter()
            .filter_map(|snapshot| {
                let after = self.get(&snapshot.id)?.clone();
                Some((snapshot, after))
            })
            .collect();
        ctx.request_paint();
        for (before, _) in &pairs {
            fire(ctx, &before.id, DrawingEventType::PropertiesChanged);
        }
        let pairs = Rc::new(pairs);
        let redo = Rc::clone(&pairs);
        commands.push(Box::new(FnCommand::new(
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                for (before, _) in pairs.iter() {
                    store.restore(ctx, before.into(), None, Some(DrawingEventType::PropertiesChanged));
                }
                Ok(())
            },
            move |host: &mut T| {
                let (store, ctx, _) = host.shape_parts();
                for (_, after) in redo.iter() {
                    store.restore(ctx, after.into(), None, Some(DrawingEventType::PropertiesChanged));
                }
                Ok(())
            },
        )));
    }

    fn max_z(&self) -> i64 {
        self.shapes.iter().map(|s| s.z).fold(-1, i64::max)
    }

    fn min_z(&self) -> i64 {
        self.shapes.iter().map(|s| s.z).fold(1, i64::min)
    }

    // ── Validation ────────────────────────────────────────────────────────────

    fn supported_text(&self) -> String {
        let aliases: Vec<String> = SHAPE_NAME_ALIASES
            .iter()
            .filter(|(alias, _)| self.catalog.resolve(alias).is_some())
            .map(|(alias, target)| format!("{alias} -> {}", target.as_str()))
            .collect();
        let tail =
            if aliases.is_empty() { String::new() } else { format!(" (TradingView aliases: {})", aliases.join(", ")) };
        format!("Supported kinds: {}{tail}.", self.catalog.kinds().join(", "))
    }

    fn resolve_kind(&self, name: &str) -> Result<ShapeKindInfo, ShapeError> {
        self.catalog.resolve(name).ok_or_else(|| {
            ShapeError::with_supported(
                ShapeErrorCode::Kind,
                &format!(
                    "unsupported shape {}. {} Register a drawing tool to add a kind.",
                    serde_json::Value::from(name),
                    self.supported_text()
                ),
                self.catalog.kinds(),
            )
        })
    }

    /// Copy and check points: the kind's anchor count, finite values, prices
    /// where anchored, seconds rather than milliseconds.
    fn normalize_points(
        &mut self,
        points: &[ShapePoint],
        kind: &ShapeKindInfo,
        method: &str,
    ) -> Result<Vec<ShapePoint>, ShapeError> {
        let needed = min_anchor_count(kind.anchors);
        let point_count = |count: usize| format!("{count} point{}", if count == 1 { "" } else { "s" });
        if points.len() < needed {
            let hint = if needed > 1 && method == "createShape" {
                "; use createMultipointShape for multi-point kinds"
            } else {
                ""
            };
            return Err(ShapeError::new(
                ShapeErrorCode::Points,
                &format!("{} needs {}, got {}{hint}", kind.id, point_count(needed), points.len()),
            ));
        }
        let most = max_anchor_count(kind.anchors);
        if points.len() > most {
            // Extra points would be saved but never painted or hit-tested.
            return Err(ShapeError::new(
                ShapeErrorCode::Points,
                &format!(
                    "{} takes {} {}, got {}",
                    kind.id,
                    if most == needed { "exactly" } else { "at most" },
                    point_count(most),
                    points.len()
                ),
            ));
        }
        let needs_price = kind.requires_price != Some(false);
        let mut out = Vec::with_capacity(points.len());
        for (index, point) in points.iter().enumerate() {
            let mut time = point.time;
            if !time.is_finite() {
                return Err(ShapeError::new(
                    ShapeErrorCode::Points,
                    &format!("point {index} needs a finite time in Unix seconds (got {})", js_number_to_string(time)),
                ));
            }
            if let Some(price) = point.price.filter(|p| !p.is_finite()) {
                return Err(ShapeError::new(
                    ShapeErrorCode::Points,
                    &format!("point {index} has a non-finite price ({})", js_number_to_string(price)),
                ));
            }
            if needs_price && point.price.is_none() {
                // TradingView's `channel` (take the bar's open/high/low/close)
                // has no field on ShapePoint here, so it cannot be named.
                return Err(ShapeError::new(
                    ShapeErrorCode::Points,
                    &format!("{} needs a price on every point (point {index} has none)", kind.id),
                ));
            }
            if time.abs() > MILLISECOND_THRESHOLD {
                let seconds = js_round(time / 1000.);
                self.warn_once(
                    "milliseconds",
                    &format!(
                        "[raze-charts] shape point times are Unix seconds; {} looks like milliseconds and was converted to {}. Pass Math.floor(ms / 1000).",
                        js_number_to_string(time),
                        js_number_to_string(seconds)
                    ),
                );
                time = seconds;
            }
            out.push(ShapePoint { time, ..*point });
        }
        Ok(out)
    }

    fn not_found(&self, id: &str) -> ShapeError {
        ShapeError::new(
            ShapeErrorCode::NotFound,
            &format!(
                "no drawing with id {}; it was never created or has been removed",
                serde_json::Value::from(id)
            ),
        )
    }

    fn warn_once(&mut self, key: &str, message: &str) {
        if !self.warned.insert(key.to_string()) {
            return;
        }
        self.warnings.push(message.to_string());
    }

    // ── Adapter (the getShapeById handle, as methods taking the id) ───────────

    fn live(&self, id: &str) -> Result<usize, ShapeError> {
        self.position(id).ok_or_else(|| self.not_found(id))
    }

    /// One in-place edit: capture, apply, repaint, commit.
    fn edit<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        apply: impl FnOnce(&mut StoredShape),
    ) -> Result<(), ShapeError> {
        let index = self.live(id)?;
        let before = self.shapes[index].clone();
        apply(&mut self.shapes[index]);
        ctx.request_paint();
        self.commit_update(ctx, commands, id, Some(before));
        Ok(())
    }

    /// `getShapeById(id)`: an error for unknown ids (every adapter method
    /// below also fails once the drawing is removed).
    pub fn adapter(&self, id: &str) -> Result<(), ShapeError> {
        self.live(id).map(|_| ())
    }

    pub fn get_points(&self, id: &str) -> Result<Vec<ShapePoint>, ShapeError> {
        Ok(self.shapes[self.live(id)?].points.clone())
    }

    pub fn set_points<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        points: &[ShapePoint],
    ) -> Result<(), ShapeError> {
        let index = self.live(id)?;
        let shape = self.shapes[index].shape.clone();
        let kind = self.catalog.resolve(&shape).unwrap_or_else(|| unknown_kind(&shape));
        let normalized = self.normalize_points(points, &kind, "setPoints")?;
        self.edit(ctx, commands, id, |s| s.points = normalized)
    }

    pub fn set_price_level<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        price: f64,
    ) -> Result<(), ShapeError> {
        let index = self.live(id)?;
        if !price.is_finite() {
            return Err(ShapeError::new(
                ShapeErrorCode::Points,
                &format!("setPriceLevel needs a finite price (got {})", js_number_to_string(price)),
            ));
        }
        if self.shapes[index].points.is_empty() {
            return Err(ShapeError::new(
                ShapeErrorCode::Points,
                &format!("drawing {id} has no point to set a price level on"),
            ));
        }
        self.edit(ctx, commands, id, |s| s.points[0].price = Some(price))
    }

    pub fn bring_to_front<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>, id: &str) -> Result<(), ShapeError> {
        self.reorder(ctx, commands, id, ZOrderPosition::Front)
    }

    pub fn bring_forward<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>, id: &str) -> Result<(), ShapeError> {
        self.reorder(ctx, commands, id, ZOrderPosition::Forward)
    }

    pub fn send_backward<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>, id: &str) -> Result<(), ShapeError> {
        self.reorder(ctx, commands, id, ZOrderPosition::Backward)
    }

    pub fn send_to_back<T: ShapeStoreHost>(&mut self, ctx: &mut ChartContext, commands: &mut CommandStack<T>, id: &str) -> Result<(), ShapeError> {
        self.reorder(ctx, commands, id, ZOrderPosition::Back)
    }

    /// Overrides plus `text`.
    pub fn get_properties(&self, id: &str) -> Result<ShapeProperties, ShapeError> {
        let shape = &self.shapes[self.live(id)?];
        let mut props = shape.overrides.clone();
        props.insert("text".to_string(), shape.text.clone().into());
        Ok(props)
    }

    /// Merge overrides; `text` replaces the label. One undo step, one
    /// properties_changed event.
    pub fn set_properties<T: ShapeStoreHost>(
        &mut self,
        ctx: &mut ChartContext,
        commands: &mut CommandStack<T>,
        id: &str,
        props: &ShapeProperties,
    ) -> Result<(), ShapeError> {
        self.live(id)?;
        let mut overrides = props.clone();
        let text = overrides.remove("text");
        if let Some(text) = text.as_ref().filter(|t| !t.is_string()) {
            return Err(ShapeError::new(
                ShapeErrorCode::Option,
                &format!("text must be a string (got {})", type_of(text)),
            ));
        }
        self.edit(ctx, commands, id, |s| {
            if let Some(serde_json::Value::String(text)) = text {
                s.text = text;
            }
            s.overrides.extend(overrides);
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::core::context::tests::context;

    /// The chart's part a shape step mutates.
    struct Host {
        shapes: ShapeStore,
        ctx: ChartContext,
        commands: CommandStack<Host>,
    }

    impl ShapeStoreHost for Host {
        fn shape_parts(&mut self) -> (&mut ShapeStore, &mut ChartContext, &mut CommandStack<Self>) {
            (&mut self.shapes, &mut self.ctx, &mut self.commands)
        }
    }

    fn host() -> Host {
        Host { shapes: ShapeStore::new(), ctx: context(), commands: CommandStack::new() }
    }

    fn host_with(catalog: Rc<dyn ShapeKindCatalog>) -> Host {
        Host { shapes: ShapeStore::with_catalog(catalog), ..host() }
    }

    const NOW_SECONDS: f64 = 1_700_000_000.;

    #[allow(non_snake_case)]
    fn P(offset: f64, price: f64) -> ShapePoint {
        ShapePoint { time: NOW_SECONDS + offset * 60., price: Some(price) }
    }

    fn at(time: f64) -> ShapePoint {
        ShapePoint { time, price: None }
    }

    fn kind(shape: &str) -> ShapeCreateInput {
        ShapeCreateInput { shape: Some(shape.into()), ..Default::default() }
    }

    impl Host {
        fn create(&mut self, points: &[ShapePoint], options: &ShapeCreateInput) -> Result<EntityId, ShapeError> {
            self.shapes.create_points(&mut self.ctx, &mut self.commands, points, options)
        }

        fn undo(&mut self) {
            CommandStack::undo_within(self, |h| &mut h.commands).unwrap();
        }

        fn redo(&mut self) {
            CommandStack::redo_within(self, |h| &mut h.commands).unwrap();
        }

        fn order(&self) -> String {
            self.shapes.list().iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(",")
        }

        /// The drawing events since the last call: (id, type).
        fn events(&self) -> Vec<(String, String)> {
            self.ctx
                .take_events()
                .into_iter()
                .filter_map(|e| match e {
                    ChartEvent::Drawing { id, event } => Some((id, event)),
                    _ => None,
                })
                .collect()
        }

        fn reorder(&mut self, id: &str, position: ZOrderPosition) {
            self.shapes.reorder(&mut self.ctx, &mut self.commands, id, position).unwrap();
        }
    }

    fn props(value: serde_json::Value) -> ShapeProperties {
        value.as_object().unwrap().clone()
    }

    // tests/stores-contract.mjs, "Shapes: kind validation and aliases".
    #[test]
    fn kinds_are_validated_and_aliases_resolve() {
        let mut h = host();
        let unknown = h.create(&[P(0., 100.)], &kind("arrow_up")).unwrap_err();
        let warned = h.shapes.take_warnings();
        assert_eq!(unknown.code, ShapeErrorCode::Kind, "createShape('arrow_up') rejects with a typed ShapeError");
        assert!(
            unknown.message.contains(
                "Supported kinds: trend_line, horizontal_line, vertical_line, ray, extended_line, measure, fib_retracement, rectangle, text ("
            ) && unknown.message.contains("extended -> extended_line"),
            "the error lists the supported kinds and TradingView aliases: {}",
            unknown.message
        );
        assert!(unknown.message.starts_with("[raze-charts:E_SHAPE_KIND] unsupported shape \"arrow_up\". "));
        assert!(unknown.supported.contains(&"text".to_string()) && !unknown.supported.contains(&"extended".to_string()));
        assert!(warned.len() == 1 && warned[0].contains("arrow_up"), "the rejection is also warned once");
        h.create(&[P(0., 100.)], &kind("arrow_up")).unwrap_err();
        assert!(h.shapes.take_warnings().is_empty(), "repeating the same bad call does not spam");
        assert!(h.shapes.list().is_empty(), "rejected shapes are never stored or saved");

        let extended = h.create(&[P(0., 100.), P(5., 105.)], &kind("extended")).unwrap();
        assert_eq!(h.shapes.get(&extended).unwrap().shape, "extended_line", "TradingView 'extended' maps to extended_line");
        let range = h.create(&[P(0., 100.), P(5., 105.)], &kind("date_and_price_range")).unwrap();
        assert_eq!(h.shapes.get(&range).unwrap().shape, "measure");
        assert_eq!(SHAPE_NAME_ALIASES[0], ("extended", BuiltinDrawingToolId::ExtendedLine));
        let mut builtin: Vec<&str> = BUILTIN_SHAPE_TOOLS.iter().map(|t| t.id.as_str()).collect();
        let mut kinds = builtin_shape_catalog().kinds();
        builtin.sort_unstable();
        kinds.sort();
        assert_eq!(builtin, kinds, "the built-in catalog lists every built-in tool");
        let defaulted = h.create(&[P(0., 99.)], &ShapeCreateInput::default()).unwrap();
        assert_eq!(h.shapes.get(&defaulted).unwrap().shape, "horizontal_line", "an omitted shape defaults to horizontal_line");
    }

    // tests/stores-contract.mjs, "Shapes: point and option validation".
    #[test]
    fn points_are_validated() {
        let mut h = host();
        let points_error = |r: Result<EntityId, ShapeError>| {
            let e = r.unwrap_err();
            assert_eq!(e.code, ShapeErrorCode::Points, "{}", e.message);
            e.message
        };
        let nan = points_error(h.create(&[ShapePoint { time: f64::NAN, price: Some(f64::NAN) }], &kind("horizontal_line")));
        assert!(nan.contains("finite time"), "NaN times reject");
        let bad = points_error(h.create(&[ShapePoint { time: NOW_SECONDS, price: Some(f64::INFINITY) }], &kind("text")));
        assert!(bad.contains("non-finite price (Infinity)"), "non-finite prices reject");
        assert!(points_error(h.create(&[at(NOW_SECONDS)], &kind("horizontal_line"))).contains("needs a price"));
        let one = points_error(h.create(&[P(0., 100.)], &kind("trend_line")));
        assert!(one.contains("needs 2 points, got 1; use createMultipointShape"), "{one}");
        let extra = points_error(h.create(&[P(0., 100.), P(1., 100.), P(2., 100.)], &kind("trend_line")));
        assert!(extra.contains("trend_line takes exactly 2 points, got 3"), "{extra}");
        points_error(h.create(&[P(0., 100.), P(1., 100.)], &kind("horizontal_line")));
        let text = points_error(h.create(&[at(NOW_SECONDS)], &kind("text")));
        assert!(text.contains("text needs a price on every point (point 0 has none)"), "{text}");
        let trend = points_error(h.create(&[P(0., 100.), at(NOW_SECONDS + 60.)], &kind("trend_line")));
        assert!(trend.contains("point 1 has none"));
        let vertical = h.create(&[at(NOW_SECONDS)], &kind("vertical_line")).unwrap();
        assert_eq!(h.shapes.get(&vertical).unwrap().points[0].price, None, "vertical_line still takes a time alone");
        h.shapes.remove(&mut h.ctx, &mut h.commands, &vertical);
        assert!(h.shapes.list().is_empty());
        h.shapes.take_warnings();

        let ms = (NOW_SECONDS + 30.) * 1000.;
        let converted = h
            .create(&[ShapePoint { time: ms, price: Some(1.) }, ShapePoint { time: ms + 60_000., price: Some(2.) }], &kind("trend_line"))
            .unwrap();
        let warnings = h.shapes.take_warnings();
        let points = &h.shapes.get(&converted).unwrap().points;
        assert_eq!((points[0].time, points[1].time), (NOW_SECONDS + 30., NOW_SECONDS + 90.), "millisecond times are converted");
        assert!(warnings.len() == 1 && warnings[0].contains("looks like milliseconds"), "{warnings:?}");

        let Host { shapes, ctx, commands } = &mut h;
        let mut set = |points: &[ShapePoint]| shapes.set_points(ctx, commands, &converted, points).unwrap_err().message;
        assert!(set(&[ShapePoint { time: NOW_SECONDS, price: Some(f64::NAN) }, P(1., 1.)]).contains("non-finite price"));
        assert!(set(&[P(0., 1.)]).contains("needs 2 points"), "setPoints keeps the kind's anchor count");
        assert!(set(&[P(0., 1.), P(1., 1.), P(2., 1.)]).contains("takes exactly 2 points, got 3"));
        assert!(set(&[P(0., 1.), at(NOW_SECONDS)]).contains("needs a price on every point"));
        let first = shapes.list()[0].id.clone();
        let level = shapes.set_price_level(ctx, commands, &first, f64::NAN).unwrap_err();
        assert!(level.message.contains("finite price"), "setPriceLevel rejects non-finite prices");
    }

    // tests/stores-contract.mjs, "Shapes: getShapeById on unknown or removed ids".
    #[test]
    fn unknown_and_removed_ids_are_errors() {
        let mut h = host();
        let missing = h.shapes.adapter("nope").unwrap_err();
        assert!(missing.message.contains("no drawing with id \"nope\"") && missing.code == ShapeErrorCode::NotFound);
        let id = h.create(&[P(0., 100.)], &kind("horizontal_line")).unwrap();
        h.shapes.adapter(&id).unwrap();
        h.shapes.remove(&mut h.ctx, &mut h.commands, &id);
        assert!(h.shapes.get_points(&id).unwrap_err().message.contains("has been removed"));
        let edit = h.shapes.set_properties(&mut h.ctx, &mut h.commands, &id, &props(serde_json::json!({ "text": "x" })));
        assert!(edit.unwrap_err().message.contains("has been removed"), "a stale handle never silently drops edits");
    }

    // tests/stores-contract.mjs, "Shapes: text setter".
    #[test]
    fn set_properties_sets_the_label_and_merges_overrides() {
        let mut h = host();
        for shape in ["horizontal_line", "text"] {
            let mut overrides = ShapeProperties::new();
            overrides.insert("linecolor".into(), "#abc".into());
            let options = ShapeCreateInput { text: Some("Old".into()), overrides: Some(overrides), ..kind(shape) };
            let id = h.create(&[P(0., 100.)], &options).unwrap();
            h.events();
            let pushes = h.commands.undo_depth();
            let Host { shapes, ctx, commands } = &mut h;
            shapes.set_properties(ctx, commands, &id, &props(serde_json::json!({ "text": "x", "linewidth": 2 }))).unwrap();
            let s = h.shapes.get(&id).unwrap();
            assert!(s.text == "x" && !s.overrides.contains_key("text"), "{shape}: the text updates the label, not an override");
            assert!(s.overrides["linewidth"] == 2 && s.overrides["linecolor"] == "#abc", "{shape}: other properties merge");
            let events = h.events();
            assert!(events.len() == 1 && events[0].1 == "properties_changed", "{shape}: one properties_changed event");
            assert_eq!(h.commands.undo_depth(), pushes + 1, "{shape}: the edit is a single undo step");
            assert_eq!(h.shapes.get_properties(&id).unwrap()["text"], "x", "{shape}: getProperties includes the text");
            h.undo();
            let s = h.shapes.get(&id).unwrap();
            assert!(s.text == "Old" && !s.overrides.contains_key("linewidth"), "{shape}: undo restores text and overrides");
            h.redo();
            assert_eq!(h.shapes.get(&id).unwrap().text, "x", "{shape}: redo reapplies the text");
        }
        let id = h.shapes.list()[0].id.clone();
        let Host { shapes, ctx, commands } = &mut h;
        let bad = shapes.set_properties(ctx, commands, &id, &props(serde_json::json!({ "text": 12 }))).unwrap_err();
        assert!(bad.message.contains("text must be a string (got number)") && bad.code == ShapeErrorCode::Option);

        let label = h.shapes.get(&id).unwrap().text.clone();
        h.events();
        let pushes = h.commands.undo_depth();
        let Host { shapes, ctx, commands } = &mut h;
        shapes.set_properties(ctx, commands, &id, &ShapeProperties::new()).unwrap();
        assert!(
            h.shapes.get(&id).unwrap().text == label && h.events().is_empty() && h.commands.undo_depth() == pushes,
            "no text leaves the label unchanged and records nothing"
        );
        // `{ ...getProperties(), text: maybe, linewidth: 4 }` with `maybe` undefined.
        let mut edit = h.shapes.get_properties(&id).unwrap();
        edit.remove("text");
        edit.insert("linewidth".into(), 4.into());
        let Host { shapes, ctx, commands } = &mut h;
        shapes.set_properties(ctx, commands, &id, &edit).unwrap();
        let s = h.shapes.get(&id).unwrap();
        assert!(s.text == label && s.overrides["linewidth"] == 4 && !s.overrides.contains_key("text"));
    }

    // tests/stores-contract.mjs, "Shapes: integer z-order".
    #[test]
    fn z_order_is_integer_and_undoable() {
        let mut h = host();
        let line = |price: f64| [P(0., price)];
        let a = h.create(&line(1.), &kind("horizontal_line")).unwrap();
        let b = h.create(&line(2.), &kind("horizontal_line")).unwrap();
        let c = h.create(&line(3.), &kind("horizontal_line")).unwrap();
        let abc = |x: &str, y: &str, z: &str| format!("{x},{y},{z}");
        assert_eq!(h.order(), abc(&a, &b, &c), "new drawings stack on top");
        h.reorder(&a, ZOrderPosition::Front);
        h.reorder(&b, ZOrderPosition::Front);
        h.reorder(&a, ZOrderPosition::Front);
        assert_eq!(h.order(), abc(&c, &b, &a), "bringToFront always moves to the very top");
        let pushes = h.commands.undo_depth();
        h.reorder(&a, ZOrderPosition::Front);
        h.reorder(&c, ZOrderPosition::Back);
        assert!(h.commands.undo_depth() == pushes && h.order() == abc(&c, &b, &a), "moves that change nothing record nothing");
        h.events();
        h.reorder(&c, ZOrderPosition::Forward);
        assert_eq!(h.order(), abc(&b, &c, &a), "bringForward swaps with the drawing directly above");
        let events = h.events();
        assert!(!events.is_empty() && events.iter().all(|(_, t)| t == "properties_changed"), "z moves emit properties_changed");
        h.reorder(&a, ZOrderPosition::Backward);
        assert_eq!(h.order(), abc(&b, &a, &c), "sendBackward swaps with the drawing directly below");
        h.reorder(&c, ZOrderPosition::Back);
        assert!(h.order() == abc(&c, &b, &a) && h.shapes.get(&c).unwrap().z_order == ShapeZOrder::Bottom);
        let ops = h.shapes.available_z_order_operations(&c).unwrap();
        assert!(ops.bring_forward_enabled && ops.bring_to_front_enabled && !ops.send_backward_enabled && !ops.send_to_back_enabled);
        let top = h.shapes.available_z_order_operations(&a).unwrap();
        assert!(!top.bring_forward_enabled && !top.bring_to_front_enabled && top.send_backward_enabled && top.send_to_back_enabled);
        h.undo();
        assert_eq!(h.order(), abc(&b, &a, &c), "each z move is one undo step");
        h.undo();
        h.undo();
        assert_eq!(h.order(), abc(&c, &b, &a), "undo walks z moves back in order");
        h.redo();
        assert_eq!(h.order(), abc(&b, &c, &a), "redo reapplies a z move");

        let bottom = h.create(&line(4.), &ShapeCreateInput { z_order: Some(ShapeZOrder::Bottom), ..kind("horizontal_line") }).unwrap();
        assert_eq!(h.shapes.list()[0].id, bottom, "zOrder: 'bottom' places a new drawing under every other one");
        let saved = h.shapes.snapshot();
        assert_eq!(saved.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(","), h.order(), "snapshots are in paint order");

        // Equal z (for example a disableUndo drawing created between undo steps) still reorders strictly.
        let mut tie = host();
        for (shape, id, z) in [(&saved[0], "shape_90", 5.), (&saved[1], "shape_91", 5.), (&saved[2], "shape_92", 6.)] {
            let input = ShapeRestoreInput { id: id.into(), z: Some(z), ..ShapeRestoreInput::from(shape) };
            tie.shapes.restore(&mut tie.ctx, input, None, None);
        }
        tie.reorder("shape_90", ZOrderPosition::Forward);
        assert_eq!(tie.order(), "shape_91,shape_90,shape_92", "ties are broken by renumbering the stack");
        assert_eq!(tie.commands.undo_depth(), 1, "a renumbering move is still a single undo step");
        tie.undo();
        assert_eq!(tie.order(), "shape_90,shape_91,shape_92", "undoing a renumbering restores every z");
    }

    fn restore_input(id: &str, shape: &str, points: Vec<ShapePoint>, z_order: ShapeZOrder) -> ShapeRestoreInput {
        ShapeRestoreInput {
            id: id.into(),
            shape: shape.into(),
            points,
            text: String::new(),
            lock: false,
            disable_selection: false,
            disable_save: false,
            disable_undo: false,
            show_in_objects_tree: true,
            hidden: false,
            z: None,
            z_order,
            overrides: ShapeProperties::new(),
        }
    }

    // tests/stores-contract.mjs, "Shapes: restore, catalogs and ids".
    #[test]
    fn restore_catalogs_and_ids() {
        let mut h = host();
        h.shapes.restore(&mut h.ctx, restore_input("shape_7", "extended", vec![P(0., 100.), P(1., 100.)], ShapeZOrder::Bottom), None, None);
        assert_eq!(h.shapes.get("shape_7").unwrap().shape, "extended_line", "restore resolves aliases and assigns z");
        h.shapes.restore(&mut h.ctx, restore_input("shape_8", "flag", vec![P(0., 100.)], ShapeZOrder::Top), None, None);
        let warned = h.shapes.take_warnings();
        assert!(
            h.shapes.get("shape_8").unwrap().shape == "flag" && warned.len() == 1 && warned[0].contains("unsupported kind \"flag\""),
            "a loaded unknown kind is kept for saving but warned about"
        );
        assert_eq!(h.order(), "shape_7,shape_8", "restoring without z keeps the snapshot order");
        assert_eq!(h.create(&[P(0., 5.)], &ShapeCreateInput::default()).unwrap(), "shape_9", "restored ids are reserved");
        assert_eq!(host().create(&[P(0., 100.)], &ShapeCreateInput::default()).unwrap(), "shape_1", "ids are per chart");

        let tools: Rc<RefCell<Vec<ShapeToolDescriptor>>> =
            Rc::new(RefCell::new(BUILTIN_SHAPE_TOOLS.iter().map(BuiltinShapeTool::descriptor).collect()));
        let live = Rc::clone(&tools);
        let mut custom = host_with(create_shape_kind_catalog(move || live.borrow().clone()));
        assert_eq!(custom.create(&[P(0., 1.), P(1., 1.)], &kind("arrow_marker")).unwrap_err().code, ShapeErrorCode::Kind);
        tools.borrow_mut().push(ShapeToolDescriptor {
            id: "arrow_marker".into(),
            anchors: DrawingAnchorSpec::Count(2),
            aliases: vec!["arrow".into()],
            requires_price: None,
        });
        let arrow = custom.create(&[P(0., 1.), P(1., 1.)], &kind("arrow")).unwrap();
        assert_eq!(custom.shapes.get(&arrow).unwrap().shape, "arrow_marker", "a live catalog accepts later tools, aliases included");

        let one = |id: &str, anchors: DrawingAnchorSpec, requires_price: Option<bool>| {
            let tool = ShapeToolDescriptor { id: id.into(), anchors, aliases: Vec::new(), requires_price };
            create_shape_kind_catalog(move || vec![tool.clone()])
        };
        let mut free = host_with(one("path", DrawingAnchorSpec::Path { min: 3, max: None, finish: DrawingAnchorFinish::Enter }, None));
        assert!(free.create(&[P(0., 1.), P(1., 1.)], &kind("path")).unwrap_err().message.contains("needs 3 points"));
        let many: Vec<ShapePoint> = (0..40).map(|i| P(i as f64, 100. + i as f64)).collect();
        let path = free.create(&many, &kind("path")).unwrap();
        assert_eq!(free.shapes.get(&path).unwrap().points.len(), 40, "free-form specs without max take any number of points");
        let mut bounded =
            host_with(one("polyline", DrawingAnchorSpec::Path { min: 2, max: Some(4), finish: DrawingAnchorFinish::Either }, None));
        let over = bounded.create(&many[..5], &kind("polyline")).unwrap_err();
        assert!(over.code == ShapeErrorCode::Points && over.message.contains("polyline takes at most 4 points, got 5"));

        // A catalog built from tool definitions that do not declare requires_price (the drawing-tool registry).
        let mut registry_like = host_with(create_shape_kind_catalog(|| {
            let mut tools: Vec<ShapeToolDescriptor> = BUILTIN_SHAPE_TOOLS
                .iter()
                .map(|t| ShapeToolDescriptor { requires_price: None, ..t.descriptor() })
                .collect();
            tools.push(ShapeToolDescriptor { id: "marker".into(), anchors: DrawingAnchorSpec::Count(1), aliases: Vec::new(), requires_price: None });
            tools
        }));
        assert!(registry_like.create(&[at(NOW_SECONDS)], &kind("vertical_line")).is_ok(), "vertical_line stays time-only");
        assert_eq!(registry_like.create(&[at(NOW_SECONDS)], &kind("text")).unwrap_err().code, ShapeErrorCode::Points);
        assert_eq!(registry_like.create(&[at(NOW_SECONDS)], &kind("marker")).unwrap_err().code, ShapeErrorCode::Points);
        let mut time_only = host_with(one("session_break", DrawingAnchorSpec::Count(1), Some(false)));
        assert!(time_only.create(&[at(NOW_SECONDS)], &kind("session_break")).is_ok(), "requires_price: false takes a time alone");

        let mut kept = host();
        kept.shapes.restore(&mut kept.ctx, restore_input("shape_5", "flag", vec![P(0., 100.)], ShapeZOrder::Top), None, None);
        let Host { shapes, ctx, commands } = &mut kept;
        shapes.set_points(ctx, commands, "shape_5", &[P(1., 100.), P(2., 100.)]).unwrap();
        assert_eq!(kept.shapes.get("shape_5").unwrap().points.len(), 2, "a loaded unregistered kind keeps editable points");
    }

    // tests/drawing-events.mjs, at the store: a drag is one points_changed and
    // one undo step; removing the selected drawing clears the selection.
    #[test]
    fn gestures_commit_once_and_removal_clears_the_selection() {
        let mut h = host();
        let id = h.create(&[P(150., 100.)], &kind("horizontal_line")).unwrap();
        assert_eq!(h.events(), vec![(id.clone(), "create".to_string())]);
        let before = h.shapes.capture(&id);
        h.shapes.get_mut(&id).unwrap().points[0].price = Some(95.);
        h.shapes.get_mut(&id).unwrap().points[0].price = Some(90.);
        let Host { shapes, ctx, commands } = &mut h;
        shapes.commit_update(ctx, commands, &id, before);
        assert_eq!(h.events(), vec![(id.clone(), "points_changed".to_string())], "a drag commits one points_changed");
        h.undo();
        assert_eq!(h.shapes.get(&id).unwrap().points[0].price, Some(100.), "the drag is one undo step");
        assert_eq!(h.events(), vec![(id.clone(), "points_changed".to_string())]);

        let Host { shapes, ctx, commands } = &mut h;
        shapes.set_hidden(ctx, commands, &id, true);
        assert_eq!(h.events(), vec![(id.clone(), "hide".to_string())]);
        h.undo();
        assert_eq!(h.events(), vec![(id.clone(), "show".to_string())], "undoing a hide shows");

        h.ctx.selected_shape_id = Some(id.clone());
        h.shapes.remove(&mut h.ctx, &mut h.commands, &id);
        assert!(h.ctx.selected_shape_id.is_none(), "removing the selected drawing clears the selection");
        assert_eq!(h.events(), vec![(id.clone(), "remove".to_string())]);
        h.undo();
        assert!(h.shapes.get(&id).is_some() && h.events() == vec![(id.clone(), "create".to_string())], "undo puts it back");

        let second = h.create(&[P(1., 1.)], &kind("horizontal_line")).unwrap();
        h.shapes.remove_all(&mut h.ctx, &mut h.commands);
        assert!(h.shapes.list().is_empty());
        h.undo();
        assert_eq!(h.order(), format!("{id},{second}"), "remove_all is one undo step that restores the order");
    }

    #[test]
    fn a_layout_round_trips_through_json() {
        let mut h = host();
        let mut overrides = ShapeProperties::new();
        overrides.insert("linecolor".into(), "#ff0000".into());
        h.create(&[P(0., 1.), P(1., 2.)], &ShapeCreateInput { overrides: Some(overrides), ..kind("trend_line") }).unwrap();
        h.create(&[at(NOW_SECONDS)], &kind("vertical_line")).unwrap();
        let json = serde_json::to_string(&h.shapes.snapshot()).unwrap();
        assert!(json.contains("\"zOrder\":\"top\"") && json.contains("\"showInObjectsTree\":true"), "{json}");
        let saved: Vec<ShapeRestoreInput> = serde_json::from_str(&json).unwrap();
        let mut loaded = host();
        for shape in saved {
            loaded.shapes.restore(&mut loaded.ctx, shape, None, None);
        }
        assert_eq!(loaded.shapes.snapshot(), h.shapes.snapshot());
        // A version-1 drawing without z or disableSave.
        let old: ShapeRestoreInput = serde_json::from_str(
            r#"{"id":"shape_3","shape":"text","points":[{"time":1700000000,"price":1}],"text":"Hi","lock":false,
                "disableSelection":false,"disableUndo":false,"showInObjectsTree":true,"hidden":false,"zOrder":"top","overrides":{}}"#,
        )
        .unwrap();
        assert!(old.z.is_none() && !old.disable_save);
    }
}
