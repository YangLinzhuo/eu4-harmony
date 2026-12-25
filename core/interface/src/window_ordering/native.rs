//! Native first-scene preparation, without a graphics submission.
//! Call only outside native candidate iteration, under presentation ownership.
//! Evidence: research/window-input-refresh.md and window-activation.md.
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    layout::PtrVec,
    memory::Memory,
    points::{GameFunction, Point},
};
use eu4_harmony_core_render::input::GameCursor;

const WALK: GameFunction<5> = GameFunction::at(0x14dd7a0);
const HITS: GameFunction<4> = GameFunction::at(0x14dda50);
const INSERT: GameFunction<3> = GameFunction::at(0xcc220);
const QUALIFY: GameFunction<1> = GameFunction::at(0x14defd0);
const COUNT: usize = 0x23494d0;
use eu4_harmony_core_native::objects::{
    campaign::functions::YES,
    gui::{classes, globals},
    GuiElement, GuiManager, GuiScene, GuiTextBox, GuiTextRenderer, GuiWindow, MouseInput,
};
const HIT_LIST: usize = 0x58;
const OWNER_LIST: usize = 0x70;
const CURSOR: usize = 0x48;
const PREPARED_CURSOR: usize = 0x50;
const HIT_STATE: usize = 0x8f;
const CURRENT_HIT: usize = 0x130;
pub(super) const ROOT: usize = 0x110;
const WINDOW_NODE: usize = 0xa30;
const CHILDREN_SHOWN: usize = 0x178;
pub(super) const PARENT_SLOT: usize = 0xe8;
pub(super) const SCROLLBAR_CLASS: usize = 0x1d93748;
pub(super) const SCROLLBAR_PARENT: usize = 0x1554660;
pub(super) const SCROLLBAR_CONTAINER_CLASS: usize = 0x1d60238;
pub(super) const BASE_ICON_CLASS: usize = 0x1d96d00;
pub(super) const GAME_ICON_CLASS: usize = 0x1d585c8;
pub(super) const ICON_PARENT: usize = 0x1586190;
pub(super) const HANDLED: usize = 0x54;
pub(super) const BUTTON_NODE: usize = 0x290;
pub(super) const BUTTON_EXTRA: usize = 0x188;
pub(super) const SCROLLBAR_CONTAINER: usize = 0x528;
pub(super) const ATTACHED_NODE: usize = 0x168;
pub(super) use super::placement::PARENT;

pub(super) fn scene(m: &Memory) -> Result<Option<(GuiManager, GuiScene)>> {
    let Some(manager) = GuiManager::current(m)? else {
        return Ok(None);
    };
    Ok(manager.scene(m)?.map(|scene| (manager, scene)))
}

pub(super) fn window_node(m: &Memory, root: GuiWindow) -> Result<usize> {
    let gui = root.gui_addr();
    if m.ptr(gui)? != m.at(classes::WINDOW_GUI) {
        return Err("ordering requires the ordinary window GUI interface".into());
    }
    let node = m.ptr(root.addr() + WINDOW_NODE)?;
    let Some(node_obj) = GuiTextRenderer::from_addr(node) else {
        return Err("window container ownership changed".into());
    };
    if node_obj.owner(m)?.map(GuiElement::addr) != Some(gui) {
        return Err("window container ownership changed".into());
    }
    Ok(node)
}

/// Only the checked ordinary window GUI interface permits subtracting 0x30.
pub(super) fn window_of(m: &Memory, node: usize) -> Result<Option<GuiWindow>> {
    let Some(node_obj) = GuiTextRenderer::from_addr(node) else {
        return Ok(None);
    };
    let Some(owner) = node_obj.owner(m)? else {
        return Ok(None);
    };
    if !owner.is_class(m, classes::WINDOW_GUI)? {
        return Ok(None);
    }
    let root = owner.addr().checked_sub(GuiWindow::GUI).and_then(GuiWindow::from_addr).ok_or("invalid window GUI address")?;
    Ok((window_node(m, root)? == node).then_some(root))
}

/// Bounded cycle detector for scene-tree parent walks: keeps up to 16 ancestors
/// on the stack (covering all normal UI depths with zero heap allocation) and
/// spills into a `BTreeSet` only beyond 16 hops while enforcing the 1024-node cap.
struct AncestorGuard {
    stack: [usize; 16],
    depth: usize,
    overflow: Option<std::collections::BTreeSet<usize>>,
}

impl AncestorGuard {
    fn new() -> Self {
        Self { stack: [0; 16], depth: 0, overflow: None }
    }

    fn visit(&mut self, node: usize) -> Result<()> {
        if self.depth >= 1024 {
            return Err("window ancestor chain loops or exceeds its bound".into());
        }
        if let Some(seen) = self.overflow.as_mut() {
            if !seen.insert(node) {
                return Err("window ancestor chain loops or exceeds its bound".into());
            }
        } else if self.stack[..self.depth].contains(&node) {
            return Err("window ancestor chain loops or exceeds its bound".into());
        } else if self.depth < self.stack.len() {
            self.stack[self.depth] = node;
        } else {
            let mut seen: std::collections::BTreeSet<usize> = self.stack.into_iter().collect();
            seen.insert(node);
            self.overflow = Some(seen);
        }
        self.depth += 1;
        Ok(())
    }
}

/// Whether `root` is an ordinary live window whose scene container sits
/// directly under the first GUI scene root (top-level window, not a nested
/// subwindow or list row).
pub(super) fn is_top_level_window(m: &Memory, root: GuiWindow) -> Result<bool> {
    if root.dead(m)? || !root.open(m)? {
        return Ok(false);
    }
    let Some((_, scene)) = scene(m)? else {
        return Ok(false);
    };
    let node = window_node(m, root)?;
    let parent = m.ptr(node + PARENT)?;
    Ok(parent == scene.addr() + ROOT)
}

pub(super) fn visible(m: &Memory, root: GuiWindow, first_root: usize) -> Result<bool> {
    if root.dead(m)? || !root.open(m)? {
        return Ok(false);
    }
    let node = window_node(m, root)?;
    let mut parent = m.ptr(node + PARENT)?;
    let mut guard = AncestorGuard::new();
    while parent != 0 {
        guard.visit(parent)?;
        let method = m.vslot(parent, 0x270)?;
        if method == m.at(0x11483a0usize) {
            if m.u8(parent + CHILDREN_SHOWN)? == 0 {
                return Ok(false);
            }
        } else if method != m.at(YES) {
            return Err("unrecognized ancestor traversal gate".into());
        }
        if parent == first_root {
            return Ok(true);
        }
        parent = m.ptr(parent + PARENT)?;
    }
    Ok(false)
}

/// Whether `ancestor` is `node` itself or lies on `node`'s parent chain up to
/// `first_root`, using a stack buffer to avoid heap allocation on shallow UI trees.
pub(super) fn is_ancestor(m: &Memory, mut node: usize, ancestor: usize, first_root: usize) -> Result<bool> {
    let mut guard = AncestorGuard::new();
    while node != 0 {
        if node == ancestor {
            return Ok(true);
        }
        if node == first_root {
            return Ok(false);
        }
        guard.visit(node)?;
        node = m.ptr(node + PARENT)?;
    }
    Ok(false)
}

pub(super) fn target_node(m: &Memory, scene: GuiScene, gui: GuiElement) -> Result<Option<usize>> {
    let hit_list = PtrVec::<GuiTextRenderer>::from_addr(scene.addr() + HIT_LIST).ok_or("null hit list")?;
    for node in hit_list.read(m, 100_000)? {
        if node.owner(m)? == Some(gui) {
            return Ok(Some(node.addr()));
        }
    }
    Ok(None)
}

pub(super) fn press_unhandled(m: &Memory, input: MouseInput) -> Result<bool> {
    Ok(input.device(m)? == MouseInput::MOUSE
        && [MouseInput::PRESSED, MouseInput::DOUBLE].contains(&input.kind(m)?)
        && [1, MouseInput::RIGHT].contains(&input.button(m)?)
        && m.u16(input.addr() + HANDLED)? == 0)
}

pub(super) fn event_handled(m: &Memory, input: MouseInput) -> bool {
    m.u16(input.addr() + HANDLED).is_ok_and(|mask| mask != 0)
}

pub(super) fn host_nodes(
    m: &Memory,
    root: GuiWindow,
    frame: Option<GuiWindow>,
    controls: &[(usize, crate::bound_element::Look)],
) -> Result<(Option<usize>, Vec<usize>)> {
    use crate::bound_element::Look;
    let mut nodes = Vec::new();
    if let Some(frame) = frame {
        nodes.push(window_node(m, frame)?);
    }
    for &(object, look) in controls {
        let class = m.ptr(object)?;
        match look {
            Look::Button if class == m.at(classes::BUTTON) => {
                nodes.push(m.ptr(object + BUTTON_NODE)?);
                let extra = m.ptr(object + BUTTON_EXTRA)?;
                if extra != 0 {
                    nodes.push(extra);
                }
            }
            Look::Text if class == m.at(classes::TEXT_BOX) => {
                let tb = GuiTextBox::from_addr(object).ok_or("null text box")?;
                nodes.push(tb.renderer(m)?.map_or(0, GuiTextRenderer::addr));
                let scrollbar = tb.scrollbar(m)?;
                if scrollbar != 0 {
                    let container = scrollbar + SCROLLBAR_CONTAINER;
                    if m.ptr(scrollbar)? != m.at(SCROLLBAR_CLASS)
                        || m.vslot(scrollbar, PARENT_SLOT)? != m.at(SCROLLBAR_PARENT)
                        || m.ptr(container)? != m.at(SCROLLBAR_CONTAINER_CLASS)
                    {
                        return Err("unrecognized attached text scrollbar container".into());
                    }
                    nodes.push(container);
                }
            }
            Look::Icon if [m.at(GAME_ICON_CLASS), m.at(BASE_ICON_CLASS)].contains(&class) => {
                if m.vslot(object, PARENT_SLOT)? != m.at(ICON_PARENT) {
                    return Err("unrecognized attached icon parent method".into());
                }
                nodes.push(m.ptr(object + ATTACHED_NODE)?);
            }
            _ => return Err(format!("unrecognized attached visual node group: {look:?}, class RVA {:#x}", class.wrapping_sub(m.at(0usize)))),
        }
    }
    let floor = match root.background(m)? {
        None => None,
        Some(background) => {
            if !background.is_class(m, classes::BACKGROUND)? {
                return Err("unrecognized host background".into());
            }
            Some(m.ptr(background.addr() + ATTACHED_NODE)?)
        }
    };
    Ok((floor, nodes))
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x1547534usize, "c6 81 f4 00 00 00 01", "window retirement flag").uses(&[GuiWindow::DEAD]),
        Point::keep(0x15464b0usize, "49 8b 86 30 0a 00 00 49 8d 4e 30 48 89 88 18 01 00 00", "window container GUI owner")
            .uses(&[WINDOW_NODE, GuiTextRenderer::OWNER]),
        Point::keep(0x1547d0busize, "48 8b 83 30 0a 00 00 c6 80 78 01 00 00 01", "window child traversal gate").uses(&[CHILDREN_SHOWN]),
        Point::keep(0x14dd80dusize, "ff 92 70 02 00 00", "scene child traversal method slot").uses(&[0x270]),
        Point::keep(0x11483a0usize, "0f b6 81 78 01 00 00 c3", "window child traversal eligibility"),
        Point::keep(YES, "b0 01 c3", "unconditional child traversal eligibility"),
        Point::keep(WALK, "4d 85 c0 0f 84 97 02 00 00 4c 8b dc 4d 89 43 18", "GUI traversal without drawing"),
        Point::keep(HITS, "4c 8b dc 55 57 41 54 41 56 41 57 48 83 ec 50", "GUI cursor hit collection"),
        Point::keep(INSERT, "40 53 55 41 55 41 57 48 83 ec 28 48 8b 41 08", "native pointer vector insertion"),
        Point::keep(QUALIFY, "48 89 5c 24 10 56 48 83 ec 20 48 8d 71 30 48 8b d9", "GUI hit eligibility refresh"),
        Point::keep(0x14dd8b3usize, "ff 05 17 bc e6 00", "traversal node statistic").uses(&[COUNT]),
        Point::keep(GuiScene::FIRST_SCENE_WALK_START, "49 8b 46 58 49 8d 56 58 48 89 42 08 49 8d be 98 02 00 00 49 8b 46 70", "GUI prepared vector headers")
            .uses(&[HIT_LIST, GuiScene::DRAW_LIST, OWNER_LIST]),
        Point::keep(0x14dd23fusize, "48 8b 02 4d 8d 46 48 48 89 42 08 4c 8b ca 49 8b 00 48 8b d7 49 8b ce 49 89 46 50", "current and prepared GUI cursor")
            .uses(&[CURSOR, PREPARED_CURSOR]),
        Point::keep(0x14e9ad6usize, "f3 0f 59 8b dc 04 00 00 f3 0f 59 83 d8 04 00 00", "GUI cursor scaling factors")
            .uses(&[GuiScene::CURSOR_SCALE_Y, GuiScene::CURSOR_SCALE_X]),
        Point::keep(0x14dd27cusize, "48 83 b9 18 01 00 00 00", "scene node GUI owner").uses(&[GuiTextRenderer::OWNER]),
        Point::keep(
            0x14deb39usize,
            "48 8b 82 18 01 00 00 48 85 c0 74 16 80 b8 c5 00 00 00 00 74 0d 80 b8 c4 00 00 00 00 75 04",
            "GUI hit-list owner visibility and liveness check",
        )
        .uses(&[GuiTextRenderer::OWNER, GuiElement::VISIBLE, GuiElement::DEAD]),
        Point::keep(0x14e9a9dusize, "4c 89 a1 30 01 00 00", "GUI manager current hit reset").uses(&[CURRENT_HIT]),
        Point::keep(0x14e9e87usize, "c6 83 8f 00 00 00 00", "GUI hit state reset").uses(&[HIT_STATE]),
        Point::keep(0x14dd098usize, "49 8d 9e 10 01 00 00", "first GUI scene root").uses(&[ROOT]),
        Point::keep(0x14dd236usize, "40 38 35 12 2d e6 00", "other camera skips ordinary GUI input lists").uses(&[globals::OTHER_CAMERA]),
        Point::keep(0x15ae9d4usize, "48 8b 89 90 02 00 00", "attached button node").uses(&[BUTTON_NODE]),
        Point::keep(0x15ae9fausize, "48 8b 8b 88 01 00 00", "attached button secondary node").uses(&[BUTTON_EXTRA]),
        Point::keep(0x1571500usize, "48 8b 89 68 01 00 00", "host background node").uses(&[ATTACHED_NODE]),
        Point::keep(0x15861a0usize, "48 8b 89 68 01 00 00", "attached icon node").uses(&[ATTACHED_NODE]),
        Point::keep(0x15857fcusize, "48 8d 05 fd 14 81 00", "attached base icon class").uses(&[BASE_ICON_CLASS]),
        Point::keep(0x10b5823usize, "48 8d 05 9e 2d ca 00", "attached game icon class").uses(&[GAME_ICON_CLASS]),
        Point::method(BASE_ICON_CLASS, PARENT_SLOT, ICON_PARENT, "attached base icon parent method"),
        Point::method(GAME_ICON_CLASS, PARENT_SLOT, ICON_PARENT, "attached game icon parent method"),
        Point::keep(0x1552872usize, "66 83 7e 54 00", "native input handled mask").uses(&[HANDLED]),
        Point::keep(0x1552bfcusize, "48 8d 05 45 0b 84 00 48 89 01", "attached scrollbar class").uses(&[SCROLLBAR_CLASS]),
        Point::keep(0x15531f1usize, "49 8d b6 28 05 00 00", "attached scrollbar embedded container").uses(&[SCROLLBAR_CONTAINER]),
        Point::keep(0x155321fusize, "48 8d 05 12 d0 80 00 48 89 06", "attached scrollbar container class").uses(&[SCROLLBAR_CONTAINER_CLASS]),
        Point::method(SCROLLBAR_CLASS, PARENT_SLOT, SCROLLBAR_PARENT, "attached scrollbar parent method"),
        Point::keep(0x152b0b0usize, "48 8b 89 18 01 00 00", "attached text node").uses(&[GuiTextBox::RENDERER]),
        Point::keep(0x152b0d3usize, "48 8b 8b a0 01 00 00 48 85 c9 74 23 48 81 c1 28 05 00 00", "attached text scrollbar group").uses(&[GuiTextBox::SCROLLBAR]),
    ]
}

fn clear(m: &Memory, vector: usize) -> Result<()> {
    let begin = m.ptr(vector)?;
    m.write(vector + 8, &begin.to_le_bytes())
}

fn append(m: &Memory, vector: usize, value: usize) -> Result<()> {
    let end = m.ptr(vector + 8)?;
    let capacity = m.ptr(vector + 16)?;
    if end < capacity {
        m.write(end, &value.to_le_bytes())?;
        m.write(vector + 8, &(end + 8).to_le_bytes())
    } else if end == capacity {
        INSERT.call(m, [vector, end, &value as *const usize as usize]).map(|_| ())
    } else {
        Err("GUI vector end exceeds its native capacity".into())
    }
}

/// Writes `values` into a cleared or partially filled native pointer vector,
/// copying the portion that fits within existing capacity in one write and
/// falling back to native insertion (`0xcc220`) only if the vector must grow.
fn append_all(m: &Memory, vector: usize, values: &[usize]) -> Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let end = m.ptr(vector + 8)?;
    let capacity = m.ptr(vector + 16)?;
    if end > capacity {
        return Err("GUI vector end exceeds its native capacity".into());
    }
    let elem = std::mem::size_of::<usize>();
    let room = (capacity - end) / elem;
    let bulk = values.len().min(room);
    if bulk > 0 {
        // SAFETY: `values` is a contiguous slice of `usize` pointers in native
        // little-endian layout, matching the game's `std::vector<void*>`.
        let bytes = unsafe { std::slice::from_raw_parts(values.as_ptr() as *const u8, bulk * elem) };
        m.write(end, bytes)?;
        m.write(vector + 8, &(end + bytes.len()).to_le_bytes())?;
    }
    for &value in &values[bulk..] {
        append(m, vector, value)?;
    }
    Ok(())
}

/// Rebuild from live tree nodes; never dereference the retired old hit array.
/// Nodes no longer reachable through visibility gates are excluded from both
/// later mouse and keyboard dispatch. Hidden GUI bytes need not be revisited:
/// showing them again puts them in this live traversal and clears their state.
pub(super) fn refresh(m: &Memory, manager: GuiManager, scene: GuiScene) -> Result<()> {
    rebuild_lists(m, scene, Some(manager))
}

/// Rebuild the first scene's prepared draw, cursor-hit, and GUI-owner lists
/// from live tree nodes, matching `0x14dd010`'s CPU pass without resetting
/// native hover state or hit ranks.
pub(super) fn prepare_lists(m: &Memory) -> Result<()> {
    let (_, scene) = scene(m)?.ok_or("missing GUI scene")?;
    rebuild_lists(m, scene, None)
}

/// Scales a `GameCursor` (`0x14e5e50` space) into GUI scene coordinates using
/// the same truncation as `0x14e9ad6..0x14e9b16`.
fn scale_cursor_to_gui(cursor: GameCursor, scale_x: f32, scale_y: f32) -> [f32; 2] {
    let [x, y] = cursor.to_gui([scale_x, scale_y]).xy();
    [x as f32, y as f32]
}

/// Rebuilds the first scene's prepared lists at `cursor` (`0x14e5e50` space)
/// when that scaled GUI point differs from the scene's last prepared cursor
/// (`PREPARED_CURSOR`).
///
/// `0x14e9a70` updates `CURSOR` and immediately runs `0x14defd0` against the
/// previous draw's `HIT_LIST`, and `0x14ea3d0` explicitly skips `0x14dda50`
/// for wheel events (`button == 4`). While L1 frames reuse GUI draw lists
/// without running `0x14dd010`, moving the cursor onto a scrollable window and
/// scrolling before the next full frame would otherwise dispatch the first
/// wheel notch against the stale hit list and leak it to map zoom.
pub(super) fn prepare_lists_if_cursor_moved(m: &Memory, cursor: GameCursor) -> Result<()> {
    if m.u8(m.at(globals::OTHER_CAMERA))? != 0 {
        return Ok(());
    }
    let Some((_, scene)) = scene(m)? else {
        return Ok(());
    };
    let scale_x = scene.cursor_scale_x(m)?;
    let scale_y = scene.cursor_scale_y(m)?;
    let scaled = scale_cursor_to_gui(cursor, scale_x, scale_y);
    let prev_x = f32::from_bits(m.u32(scene.addr() + PREPARED_CURSOR)?);
    let prev_y = f32::from_bits(m.u32(scene.addr() + PREPARED_CURSOR + 4)?);
    if scaled[0].to_bits() == prev_x.to_bits() && scaled[1].to_bits() == prev_y.to_bits() {
        return Ok(());
    }
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&scaled[0].to_le_bytes());
    bytes[4..].copy_from_slice(&scaled[1].to_le_bytes());
    m.write(scene.addr() + CURSOR, &bytes)?;
    rebuild_lists(m, scene, None)
}

/// Returns the foremost live, visible GUI owner in the scene's prepared
/// `HIT_LIST` (`0x58`), mirroring `0x14deaf0`'s reverse-order eligibility check.
pub(super) fn hit_list_top_owner(m: &Memory) -> Result<Option<usize>> {
    let Some((_, scene)) = scene(m)? else {
        return Ok(None);
    };
    top_owner_in_hit_list(m, scene.addr() + HIT_LIST)
}

fn validate_draw_list_len(draw_begin: usize, draw_end: usize) -> Result<Option<usize>> {
    if draw_begin == 0 || draw_end <= draw_begin {
        return Ok(None);
    }
    let elem = std::mem::size_of::<usize>();
    if !(draw_end - draw_begin).is_multiple_of(elem) {
        return Err("misaligned GUI draw list vector".into());
    }
    let draw_len = (draw_end - draw_begin) / elem;
    if draw_len > 100_000 {
        return Err("GUI draw list exceeds hit-test bound".into());
    }
    Ok(Some(draw_len))
}

fn any_matching_owner(m: &Memory, nodes: &[Option<GuiTextRenderer>], matches: fn(&Memory, usize) -> bool) -> Result<bool> {
    for &node in nodes.iter().rev().flatten() {
        let Some(owner) = node.owner(m)? else {
            continue;
        };
        if owner.visible(m)? && !owner.dead(m)? && matches(m, owner.addr()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Evaluates native cursor hit-testing (`0x14dda50`) at `cursor` (`0x14e5e50`
/// space) against the already-prepared `DRAW_LIST` (`0x298`) into a local
/// buffer without mutating `scene`, `CURSOR`, or `HIT_LIST`, returning whether
/// any visible, live GUI owner under the cursor satisfies `matches` (mirroring
/// `0x14ea3d0`'s reverse-order multi-candidate wheel walk).
///
/// Safe to call on L1 presentation turns while holding `PresentationLock` and
/// no simulation crossing has invalidated the prepared frame.
pub(super) fn hit_list_any_owner_at(m: &Memory, cursor: GameCursor, matches: fn(&Memory, usize) -> bool) -> Result<bool> {
    const {
        assert!(std::mem::size_of::<Option<GuiTextRenderer>>() == std::mem::size_of::<usize>());
    }
    if m.u8(m.at(globals::OTHER_CAMERA))? != 0 {
        return Ok(false);
    }
    let Some((_, scene)) = scene(m)? else {
        return Ok(false);
    };
    let (draw_begin, draw_end) = scene.draw_list().bounds(m)?;
    let Some(draw_len) = validate_draw_list_len(draw_begin, draw_end)? else {
        return Ok(false);
    };
    let elem = std::mem::size_of::<usize>();
    let scale_x = scene.cursor_scale_x(m)?;
    let scale_y = scene.cursor_scale_y(m)?;
    let scaled = scale_cursor_to_gui(cursor, scale_x, scale_y);
    // Pre-size storage to `draw_len` so `0x14dda50` appends at most one entry
    // per draw node without ever invoking native vector growth (`0xcc220`).
    let mut storage = vec![None::<GuiTextRenderer>; draw_len];
    let begin = storage.as_mut_ptr() as usize;
    let end_cap = begin + draw_len * elem;
    let mut header = [begin, begin, end_cap];
    HITS.call(m, [scene.addr(), scene.draw_list().addr(), scaled.as_ptr() as usize, header.as_mut_ptr() as usize])?;
    let written = header[1];
    if written < begin || written > end_cap || !(written - begin).is_multiple_of(elem) {
        return Err("GUI hit-test wrote out of local buffer bounds".into());
    }
    let hit_len = (written - begin) / elem;
    any_matching_owner(m, &storage[..hit_len], matches)
}

fn top_owner_in_hit_list(m: &Memory, hit_list: usize) -> Result<Option<usize>> {
    let Some(list) = PtrVec::<GuiTextRenderer>::from_addr(hit_list) else {
        return Ok(None);
    };
    for node in list.read(m, 100_000)?.into_iter().rev() {
        let Some(owner) = node.owner(m)? else {
            continue;
        };
        if owner.visible(m)? && !owner.dead(m)? {
            return Ok(Some(owner.addr()));
        }
    }
    Ok(None)
}

fn rebuild_lists(m: &Memory, scene: GuiScene, manager_for_input_reset: Option<GuiManager>) -> Result<()> {
    let saved_count = m.bytes(m.at(COUNT), 4)?;
    let result = (|| {
        for vector in [scene.draw_list().addr(), scene.addr() + HIT_LIST, scene.addr() + OWNER_LIST] {
            clear(m, vector)?;
        }
        let identity: [f32; 16] = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
        WALK.call(m, [scene.addr(), identity.as_ptr() as usize, scene.addr() + ROOT, 0, scene.draw_list().addr()])?;
        let other_camera = m.u8(m.at(globals::OTHER_CAMERA))? != 0;
        let nodes = if manager_for_input_reset.is_some() || !other_camera {
            PtrVec::<GuiTextRenderer>::from_addr(scene.draw_list().addr()).expect("non-null draw list").read(m, 100_000)?
        } else {
            Vec::new()
        };
        if let Some(manager) = manager_for_input_reset {
            m.write(manager.addr() + CURRENT_HIT, &0usize.to_le_bytes())?;
            for &node in &nodes {
                if let Some(owner) = node.owner(m)? {
                    m.write(owner.addr() + HIT_STATE, &[0])?;
                }
            }
        }
        if !other_camera {
            m.write(scene.addr() + PREPARED_CURSOR, &m.bytes(scene.addr() + CURSOR, 8)?)?;
            HITS.call(m, [scene.addr(), scene.draw_list().addr(), scene.addr() + CURSOR, scene.addr() + HIT_LIST])?;
            let mut owners = Vec::with_capacity(nodes.len());
            for node in nodes {
                if node.owner(m)?.is_some() {
                    owners.push(node.addr());
                }
            }
            append_all(m, scene.addr() + OWNER_LIST, &owners)?;
        }
        if manager_for_input_reset.is_some() {
            // This destroys candidate wrappers, not their GUI targets. It assigns
            // fresh hit ranks without dispatching another mouse or hover event.
            QUALIFY.call(m, [scene.addr()])?;
        }
        Ok(())
    })();
    let restored = m.write(m.at(COUNT), &saved_count);
    result.and(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_all_writes_multiple_pointers_into_native_vector_capacity() {
        let m = Memory { base: 0 };
        let mut storage = [0usize; 6];
        let begin = storage.as_mut_ptr() as usize;
        let mut header = [begin, begin, begin + storage.len() * std::mem::size_of::<usize>()];
        let vector = header.as_mut_ptr() as usize;
        append_all(&m, vector, &[0x11, 0x22, 0x33, 0x44]).unwrap();
        assert_eq!(header[1], begin + 4 * std::mem::size_of::<usize>());
        assert_eq!(&storage[..4], &[0x11, 0x22, 0x33, 0x44]);
        // Clearing resets end back to begin and subsequent batch overwrites cleanly.
        clear(&m, vector).unwrap();
        assert_eq!(header[1], begin);
        append_all(&m, vector, &[0xaa, 0xbb]).unwrap();
        assert_eq!(header[1], begin + 2 * std::mem::size_of::<usize>());
        assert_eq!(&storage[..2], &[0xaa, 0xbb]);
    }

    #[test]
    fn scale_cursor_to_gui_truncates_like_native_gui_update() {
        assert_eq!(scale_cursor_to_gui(GameCursor::from_raw([1920, 1100]), 0.5, 0.5), [960.0, 550.0]);
        assert_eq!(scale_cursor_to_gui(GameCursor::from_raw([1921, 1101]), 0.5, 0.5), [960.0, 550.0]);
        assert_eq!(scale_cursor_to_gui(GameCursor::from_raw([536, 286]), 1.0, 1.0), [536.0, 286.0]);
    }

    #[test]
    fn top_owner_in_hit_list_returns_foremost_visible_live_owner() {
        let m = Memory { base: 0 };
        let mut live_back = vec![0u8; 0x100];
        live_back[GuiElement::VISIBLE] = 1;
        let mut hidden_front = vec![0u8; 0x100];
        hidden_front[GuiElement::VISIBLE] = 0;
        let mut dead_front = vec![0u8; 0x100];
        dead_front[GuiElement::VISIBLE] = 1;
        dead_front[GuiElement::DEAD] = 1;

        let make_node = |owner: usize| {
            let mut node = vec![0u8; 0x130];
            node[GuiTextRenderer::OWNER..GuiTextRenderer::OWNER + 8].copy_from_slice(&owner.to_le_bytes());
            node
        };
        let n_back = make_node(live_back.as_ptr() as usize);
        let n_hidden = make_node(hidden_front.as_ptr() as usize);
        let n_dead = make_node(dead_front.as_ptr() as usize);
        let n_empty = make_node(0);

        let storage = [n_back.as_ptr() as usize, n_hidden.as_ptr() as usize, n_dead.as_ptr() as usize, n_empty.as_ptr() as usize];
        let begin = storage.as_ptr() as usize;
        let end = begin + storage.len() * std::mem::size_of::<usize>();
        let header = [begin, end, end];
        assert_eq!(top_owner_in_hit_list(&m, header.as_ptr() as usize).unwrap(), Some(live_back.as_ptr() as usize));
    }

    #[test]
    fn validate_draw_list_len_handles_null_empty_misaligned_and_oversized_vectors() {
        let elem = std::mem::size_of::<usize>();
        assert_eq!(validate_draw_list_len(0, 0).unwrap(), None);
        assert_eq!(validate_draw_list_len(0, 8 * elem).unwrap(), None);
        assert_eq!(validate_draw_list_len(0x1000, 0x1000).unwrap(), None);
        assert_eq!(validate_draw_list_len(0x1000, 0x800).unwrap(), None);
        assert!(validate_draw_list_len(0x1000, 0x1000 + 3).is_err());
        assert!(validate_draw_list_len(0x1000, 0x1000 + 100_001 * elem).is_err());
        assert_eq!(validate_draw_list_len(0x1000, 0x1000 + 12 * elem).unwrap(), Some(12));
    }

    #[test]
    fn any_matching_owner_finds_wheel_blocking_panel_behind_non_blocking_overlay() {
        const ALLOWS_WHEEL: usize = 0x8a;
        fn blocks_wheel(m: &Memory, owner: usize) -> bool {
            m.u8(owner + ALLOWS_WHEEL).is_ok_and(|v| v == 0)
        }

        let m = Memory { base: 0 };
        let mut blocking_panel = vec![0u8; 0x100];
        blocking_panel[GuiElement::VISIBLE] = 1;
        blocking_panel[ALLOWS_WHEEL] = 0;

        let mut non_blocking_overlay = vec![0u8; 0x100];
        non_blocking_overlay[GuiElement::VISIBLE] = 1;
        non_blocking_overlay[ALLOWS_WHEEL] = 1;

        let mut hidden_blocking = vec![0u8; 0x100];
        hidden_blocking[GuiElement::VISIBLE] = 0;
        hidden_blocking[ALLOWS_WHEEL] = 0;

        let make_node = |owner: usize| {
            let mut node = vec![0u8; 0x130];
            node[GuiTextRenderer::OWNER..GuiTextRenderer::OWNER + 8].copy_from_slice(&owner.to_le_bytes());
            node
        };
        let n_panel = make_node(blocking_panel.as_ptr() as usize);
        let n_overlay = make_node(non_blocking_overlay.as_ptr() as usize);
        let n_hidden = make_node(hidden_blocking.as_ptr() as usize);

        // Overlay in front of blocking panel still matches the panel underneath.
        assert!(any_matching_owner(
            &m,
            &[GuiTextRenderer::from_addr(n_panel.as_ptr() as usize), GuiTextRenderer::from_addr(n_overlay.as_ptr() as usize)],
            blocks_wheel,
        )
        .unwrap());
        // Hidden blocking panel behind a non-blocking overlay does not match.
        assert!(!any_matching_owner(
            &m,
            &[GuiTextRenderer::from_addr(n_hidden.as_ptr() as usize), GuiTextRenderer::from_addr(n_overlay.as_ptr() as usize)],
            blocks_wheel,
        )
        .unwrap());
    }

    #[test]
    fn ancestor_guard_handles_stack_spill_cycles_and_bound() {
        // Cycle within the 16-slot stack buffer.
        let mut guard = AncestorGuard::new();
        for i in 1..=8 {
            guard.visit(i).unwrap();
        }
        assert!(guard.visit(4).is_err());

        // Exact 16-slot fill followed by 17th-slot spill into BTreeSet and cycle detection in both.
        let mut guard = AncestorGuard::new();
        for i in 1..=16 {
            guard.visit(i).unwrap();
        }
        assert!(guard.overflow.is_none());
        guard.visit(17).unwrap();
        assert!(guard.overflow.is_some());
        assert!(guard.visit(1).is_err());
        assert!(guard.visit(17).is_err());

        // Exact 1024-node bound: 1024 succeeds, 1025 errors.
        let mut guard = AncestorGuard::new();
        for i in 1..=1024 {
            guard.visit(i).unwrap();
        }
        assert!(guard.visit(1025).is_err());
    }

    #[test]
    fn is_ancestor_walks_parent_chain_and_stops_at_first_root() {
        let m = Memory { base: 0 };
        let mut nodes = vec![vec![0u8; 0x120]; 20];
        let addrs: Vec<usize> = nodes.iter().map(|n| n.as_ptr() as usize).collect();
        for i in 1..addrs.len() {
            nodes[i][PARENT..PARENT + 8].copy_from_slice(&addrs[i - 1].to_le_bytes());
        }
        let first_root = addrs[0];
        let deep = addrs[19];
        assert!(is_ancestor(&m, deep, deep, first_root).unwrap());
        assert!(is_ancestor(&m, deep, addrs[1], first_root).unwrap());
        assert!(is_ancestor(&m, deep, first_root, first_root).unwrap());
        assert!(!is_ancestor(&m, deep, 0xdeadbeef, first_root).unwrap());
        // Stops cleanly at first_root without reading above it.
        assert!(!is_ancestor(&m, first_root, 0xdeadbeef, first_root).unwrap());
    }
}
