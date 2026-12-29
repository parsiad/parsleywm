use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::geometry::{Direction, Rect, directional_neighbor};

/// Minimum proportion retained by each region adjacent to a divider.
const MIN_PROPORTION: f64 = 0.05;

// Subtracting adjacent offsets can put an exact 5% region just below the limit.
fn fits(proportion: f64) -> bool {
    proportion >= MIN_PROPORTION - 1e-12
}

/// Distinguishes between ordering adjacent windows into columns or rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arrangement {
    Columns,
    Rows,
}

/// Describes the draggable boundary between adjacent children in the tree.
#[derive(Clone)]
pub struct Divider {
    path: Vec<usize>,
    boundary: usize,
    pub arrangement: Arrangement,
    pub bounds: Rect,
    pub position: i32,
}

impl Divider {
    fn resize(&self, offsets: &mut [f64], coordinate: i32) -> Result<(), LayoutError> {
        if self.boundary >= offsets.len() {
            return Err(LayoutError::CannotResize);
        }
        let (start, span) = match self.arrangement {
            Arrangement::Columns => (self.bounds.x, self.bounds.width),
            Arrangement::Rows => (self.bounds.y, self.bounds.height),
        };
        if span == 0 {
            return Err(LayoutError::CannotResize);
        }
        let proposed = (f64::from(coordinate) - f64::from(start)) / f64::from(span);
        let lower = if self.boundary == 0 { MIN_PROPORTION } else { offsets[self.boundary - 1] + MIN_PROPORTION };
        let upper = if self.boundary == offsets.len() - 1 {
            1.0 - MIN_PROPORTION
        } else {
            offsets[self.boundary + 1] - MIN_PROPORTION
        };
        // At the minimum on both sides the bounds may even cross by a rounding error.
        if lower < upper {
            offsets[self.boundary] = proposed.clamp(lower, upper);
        }
        Ok(())
    }
}

/// Contains both the tree structure and an assignment of windows to leaves of the tree.
pub struct Layout {
    tree: Node,
    assignments: HashMap<SlotId, Tabs>,
    focused: SlotId,
    next_slot: u64,
}

/// Only occupied slots have a group. Its active index always names a member.
struct Tabs {
    windows: Vec<WindowId>,
    active: usize,
}

impl Tabs {
    fn single(window: WindowId) -> Self {
        Self { windows: vec![window], active: 0 }
    }

    fn current(&self) -> WindowId {
        self.windows[self.active]
    }
}

/// Error describing a failed attempt to modify the layout.
#[derive(Debug, PartialEq)]
pub enum LayoutError {
    DuplicateSlot(SlotId),
    InvalidChildCount,
    InvalidOffsets,
    SlotNotFound(SlotId),
    CannotRemoveLastSlot,
    CannotSplit,
    CannotResize,
}

/// Recursive structure that describes the layout's geometry.
///
/// Leaves are slots and internal nodes divide screen space.
#[derive(Debug, PartialEq)]
pub enum Node {
    Leaf { slot: SlotId },
    Split { arrangement: Arrangement, children: Vec<Node>, offsets: Vec<f64> },
}

/// Result type for [`Node::find_adjacent_subtree`].
enum AdjacentSubtree<'a> {
    TargetMissing,
    NoNeighbor,
    Found(&'a Node),
}

/// Slot identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SlotId(pub u64);

/// Window identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WindowId(pub u32);

impl Default for Layout {
    fn default() -> Layout {
        Layout::new()
    }
}

impl fmt::Display for LayoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::DuplicateSlot(slot) => write!(formatter, "slot {} occurs more than once", slot.0),
            LayoutError::InvalidChildCount => formatter.write_str("a split must have at least two children"),
            LayoutError::InvalidOffsets => {
                formatter.write_str("split offsets must leave each child at least the minimum proportion")
            }
            LayoutError::SlotNotFound(slot) => write!(formatter, "slot {} does not exist", slot.0),
            LayoutError::CannotRemoveLastSlot => formatter.write_str("the final slot cannot be removed"),
            LayoutError::CannotSplit => {
                formatter.write_str("splitting would create a region below the minimum proportion")
            }
            LayoutError::CannotResize => formatter.write_str("there is no resize boundary in that direction"),
        }
    }
}

impl std::error::Error for LayoutError {}

impl Node {
    /// Returns true if and only if the specified slot appears in the tree rooted at this node.
    fn contains(&self, target: SlotId) -> bool {
        match self {
            Node::Leaf { slot } => *slot == target,
            Node::Split { children, .. } => children.iter().any(|child| child.contains(target)),
        }
    }

    /// Finds the nearest ancestor of a target slot with an adjacent subtree in the specified direction.
    fn find_adjacent_subtree(&self, target: SlotId, direction: Direction) -> AdjacentSubtree<'_> {
        match self {
            Node::Leaf { slot } => {
                if *slot == target {
                    AdjacentSubtree::NoNeighbor
                } else {
                    AdjacentSubtree::TargetMissing
                }
            }
            Node::Split { arrangement, children, .. } => {
                for (index, child) in children.iter().enumerate() {
                    match child.find_adjacent_subtree(target, direction) {
                        AdjacentSubtree::TargetMissing => continue,
                        AdjacentSubtree::Found(neighbor) => return AdjacentSubtree::Found(neighbor),
                        AdjacentSubtree::NoNeighbor => {}
                    }

                    let sibling = match (direction, arrangement) {
                        (Direction::Left, Arrangement::Columns) | (Direction::Up, Arrangement::Rows) => {
                            index.checked_sub(1)
                        }
                        (Direction::Right, Arrangement::Columns) | (Direction::Down, Arrangement::Rows) => {
                            let next = index + 1;
                            (next < children.len()).then_some(next)
                        }
                        _ => None,
                    };
                    return sibling
                        .map_or(AdjacentSubtree::NoNeighbor, |sibling| AdjacentSubtree::Found(&children[sibling]));
                }
                AdjacentSubtree::TargetMissing
            }
        }
    }

    /// Removing a slot can expose a split along its grandparent's axis.
    /// Merge that group only if all its children still fit at the larger scale.
    fn flatten_child(&mut self, index: usize) {
        let Node::Split { arrangement, children, offsets } = self else {
            return;
        };
        let Node::Split { arrangement: axis, children: nested, offsets: inner } = &mut children[index] else {
            return;
        };
        let (start, end) = child_interval(offsets, index);
        let span = end - start;
        if axis != arrangement || !proportions(inner).all(|width| fits(span * width)) {
            return;
        }

        offsets.splice(index..index, inner.iter().map(|offset| start + offset * span));
        let nested = std::mem::take(nested);
        children.splice(index..=index, nested);
    }

    /// Remove a child by index.
    ///
    /// Redistribute the removed space in proportion to the surviving siblings’ sizes.
    /// If only a single sibling is left, it replaces the current node.
    fn remove_child(&mut self, index: usize) {
        let Node::Split { children, offsets, .. } = self else {
            unreachable!();
        };
        debug_assert!(children.len() > 1);
        children.remove(index);
        if children.len() == 1 {
            *self = children.remove(0);
        } else {
            let mut proportions: Vec<_> = proportions(offsets).collect();
            proportions.remove(index);
            let total: f64 = proportions.iter().sum();
            proportions.iter_mut().for_each(|proportion| *proportion /= total);
            *offsets = proportions_to_offsets(&proportions);
        }
    }

    /// Attempts to remove a slot in the tree rooted at this node and returns true if and only if it succeeded.
    fn remove_slot(&mut self, target: SlotId) -> bool {
        let Node::Split { children, .. } = self else {
            return false;
        };
        if let Some(index) = children.iter().position(|child| matches!(child, Node::Leaf { slot } if *slot == target)) {
            self.remove_child(index);
            return true;
        }
        if let Some(index) = children.iter_mut().position(|child| child.remove_slot(target)) {
            self.flatten_child(index);
            return true;
        }
        false
    }

    /// Creates a vector containing all slots in the tree rooted at this node.
    #[must_use]
    pub fn slots(&self) -> Vec<SlotId> {
        fn collect(node: &Node, slots: &mut Vec<SlotId>) {
            match node {
                Node::Leaf { slot } => slots.push(*slot),
                Node::Split { children, .. } => children.iter().for_each(|child| collect(child, slots)),
            }
        }
        let mut slots = Vec::new();
        collect(self, &mut slots);
        slots
    }

    /// Splits an existing slot in the tree rooted at this node in half.
    ///
    /// If the parent of the target slot is arranged in the same way as the requested arrangement, the tree is not made
    /// deeper.
    fn split_slot(&mut self, target: SlotId, arrangement: Arrangement, new_slot: SlotId) -> Result<bool, LayoutError> {
        match self {
            Node::Leaf { slot } if *slot == target => {
                *self = Node::Split {
                    arrangement,
                    children: vec![Node::Leaf { slot: target }, Node::Leaf { slot: new_slot }],
                    offsets: vec![0.5],
                };
                Ok(true)
            }
            Node::Leaf { .. } => Ok(false),
            Node::Split { arrangement: parent_arrangement, children, offsets } => {
                if *parent_arrangement == arrangement
                    && let Some(index) =
                        children.iter().position(|child| matches!(child, Node::Leaf { slot } if *slot == target))
                {
                    let (start, end) = child_interval(offsets, index);
                    let half = (end - start) / 2.0;
                    if !fits(half) {
                        return Err(LayoutError::CannotSplit);
                    }
                    offsets.insert(index, start + half);
                    children.insert(index + 1, Node::Leaf { slot: new_slot });
                    return Ok(true);
                }
                for child in children {
                    if child.split_slot(target, arrangement, new_slot)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    /// Validate the tree rooted at this node.
    ///
    /// Ensures the following:
    /// * Slots identifiers are unique.
    /// * All nodes have at least two children (a node with a single child is redundant).
    /// * Each child has at least the minimum proportion of its parent.
    pub fn validate(&self) -> Result<(), LayoutError> {
        fn visit(node: &Node, slots: &mut HashSet<SlotId>) -> Result<(), LayoutError> {
            match node {
                Node::Leaf { slot } => {
                    if slots.insert(*slot) {
                        Ok(())
                    } else {
                        Err(LayoutError::DuplicateSlot(*slot))
                    }
                }
                Node::Split { children, offsets, .. } => {
                    if children.len() < 2 {
                        return Err(LayoutError::InvalidChildCount);
                    }
                    if offsets.len() != children.len() - 1 || !proportions(offsets).all(fits) {
                        return Err(LayoutError::InvalidOffsets);
                    }
                    children.iter().try_for_each(|child| visit(child, slots))
                }
            }
        }
        visit(self, &mut HashSet::new())
    }
}

impl Layout {
    /// Assigns a window to a preferred slot or the first empty leaf, returning `None` if neither are possible.
    pub fn assign_to_empty(&mut self, window: WindowId, preferred: Option<SlotId>) -> Option<SlotId> {
        let slot = preferred
            .filter(|slot| self.tree.contains(*slot) && !self.assignments.contains_key(slot))
            .or_else(|| self.tree.slots().into_iter().find(|slot| !self.assignments.contains_key(slot)))?;
        self.assignments.insert(slot, Tabs::single(window));
        self.focused = slot;
        Some(slot)
    }

    /// Retrieves the window assigned to a particular slot, if any.
    #[must_use]
    pub fn assignment(&self, slot: SlotId) -> Option<WindowId> {
        self.assignments.get(&slot).map(Tabs::current)
    }

    /// Returns an iterator over copied slot and window pairs.
    pub fn assignments(&self) -> impl Iterator<Item = (SlotId, WindowId)> + '_ {
        self.assignments.iter().map(|(slot, tabs)| (*slot, tabs.current()))
    }

    #[must_use]
    pub fn focused_slot(&self) -> SlotId {
        self.focused
    }

    /// Retrieves the focused window, if any.
    #[must_use]
    pub fn focused_window(&self) -> Option<WindowId> {
        self.assignment(self.focused)
    }

    #[cfg(test)]
    fn from_tree(tree: Node) -> Result<Layout, LayoutError> {
        tree.validate()?;
        let slots = tree.slots();
        let focused = slots[0];
        let next_slot = slots.iter().map(|slot| slot.0).max().unwrap_or(0) + 1;
        Ok(Layout { tree, assignments: HashMap::new(), focused, next_slot })
    }

    /// Moves focus across the nearest ancestor split that has an adjacent sibling in the specified direction.
    pub fn focus_direction(&mut self, direction: Direction, geometry: &LayoutGeometry) -> bool {
        let rectangles = &geometry.rectangles;
        let Some(source) = rectangles.get(&self.focused).copied() else {
            unreachable!();
        };

        let adjacent = match self.tree.find_adjacent_subtree(self.focused, direction) {
            AdjacentSubtree::TargetMissing => unreachable!(),
            AdjacentSubtree::NoNeighbor => return false,
            AdjacentSubtree::Found(neighbor) => neighbor,
        };

        let slots = adjacent.slots();
        let candidates: Vec<_> = slots.iter().map(|slot| rectangles[slot]).collect();
        let target = directional_neighbor(source, &candidates, direction).unwrap_or(0);
        self.focused = slots[target];
        true
    }

    /// Sets the focus to a given slot.
    pub fn focus_slot(&mut self, slot: SlotId) -> Result<(), LayoutError> {
        if self.tree.contains(slot) {
            self.focused = slot;
            Ok(())
        } else {
            Err(LayoutError::SlotNotFound(slot))
        }
    }

    /// Creates a new layout with a single node and slot.
    #[must_use]
    pub fn new() -> Layout {
        let initial = SlotId(1);
        Layout { tree: Node::Leaf { slot: initial }, assignments: HashMap::new(), focused: initial, next_slot: 2 }
    }

    /// Assigns a window to a slot.
    ///
    /// An assigned window dropped onto an occupied slot swaps with its occupant.
    /// A floating window dropped onto an occupied slot evicts the occupant and returns it.
    pub fn place_window(&mut self, window: WindowId, destination: SlotId) -> Result<Option<WindowId>, LayoutError> {
        if !self.tree.contains(destination) {
            return Err(LayoutError::SlotNotFound(destination));
        }
        self.focused = destination;
        let source = self.tab_position(window);
        if source.is_some_and(|(slot, _)| slot == destination) {
            return Ok(None);
        }
        let Some(target) = self.assignments.get_mut(&destination) else {
            self.remove_window(window);
            self.assignments.insert(destination, Tabs::single(window));
            return Ok(None);
        };
        let occupant = std::mem::replace(&mut target.windows[target.active], window);
        if let Some((source, index)) = source {
            let origin = self.assignments.get_mut(&source).unwrap();
            origin.windows[index] = occupant;
            Ok(None)
        } else {
            Ok(Some(occupant))
        }
    }

    pub fn inactive_tabs(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.assignments.values().flat_map(|tabs| tabs.windows.iter().copied().filter(|&id| id != tabs.current()))
    }

    pub fn tabs(&self, slot: SlotId) -> &[WindowId] {
        self.assignments.get(&slot).map_or(&[], |tabs| &tabs.windows)
    }

    pub fn cycle_tab(&self, slot: SlotId, forward: bool) -> Option<WindowId> {
        let tabs = self.assignments.get(&slot)?;
        let count = tabs.windows.len();
        let step = if forward { 1 } else { count - 1 };
        (count > 1).then(|| tabs.windows[(tabs.active + step) % count])
    }

    /// Insert at a tab position, or append on a drop into the body of another slot.
    pub fn move_tab(&mut self, window: WindowId, slot: SlotId, index: Option<usize>) -> Result<(), LayoutError> {
        self.focus_slot(slot)?;
        if let Some((source, position)) = self.tab_position(window)
            && source == slot
            && index.is_none_or(|target| target == position)
        {
            self.activate(window);
            return Ok(());
        }
        self.remove_window(window);
        if let Some(tabs) = self.assignments.get_mut(&slot) {
            tabs.active = index.unwrap_or(tabs.windows.len()).min(tabs.windows.len());
            tabs.windows.insert(tabs.active, window);
        } else {
            self.assignments.insert(slot, Tabs::single(window));
        }
        Ok(())
    }

    pub fn activate(&mut self, window: WindowId) {
        if let Some((slot, index)) = self.tab_position(window) {
            self.assignments.get_mut(&slot).unwrap().active = index;
            self.focused = slot;
        }
    }

    /// Remove a slot, returning all its occupants in tab order.
    pub fn remove_slot(&mut self, slot: SlotId) -> Result<Vec<WindowId>, LayoutError> {
        if matches!(self.tree, Node::Leaf { .. }) {
            return Err(LayoutError::CannotRemoveLastSlot);
        }
        if !self.tree.remove_slot(slot) {
            return Err(LayoutError::SlotNotFound(slot));
        }
        let evicted = self.assignments.remove(&slot).map_or_else(Vec::new, |tabs| tabs.windows);
        if self.focused == slot {
            self.focused = self.tree.slots()[0];
        }
        Ok(evicted)
    }

    /// Removes the specified window from its corresponding slot, returning false if it is not associated to any slot.
    pub fn remove_window(&mut self, window: WindowId) -> bool {
        let Some((slot, index)) = self.tab_position(window) else { return false };
        let tabs = self.assignments.get_mut(&slot).unwrap();
        tabs.windows.remove(index);
        if tabs.windows.is_empty() {
            self.assignments.remove(&slot);
        } else if index < tabs.active || tabs.active == tabs.windows.len() {
            tabs.active -= 1;
        }
        true
    }

    /// Modify an offset based on the result of moving a divider.
    ///
    /// # Arguments
    /// - `coordinate`: The divider's new absolute x or y coordinate, depending on its [`Arrangement`].
    pub fn resize_divider(&mut self, divider: &Divider, coordinate: i32) -> Result<(), LayoutError> {
        let Some(Node::Split { offsets, .. }) = node_at_path_mut(&mut self.tree, &divider.path) else {
            return Err(LayoutError::CannotResize);
        };
        divider.resize(offsets, coordinate)
    }

    /// Project a drag without changing the tree or rounding its stored offsets.
    pub fn preview_resize(&self, bounds: Rect, divider: &Divider, coordinate: i32) -> LayoutGeometry {
        LayoutGeometry::new(&self.tree, bounds, Some((divider, coordinate)))
    }

    /// Find, if it exists, the slot that contains the given window.
    #[must_use]
    pub fn slot_for_window(&self, window: WindowId) -> Option<SlotId> {
        self.tab_position(window).map(|(slot, _)| slot)
    }

    fn tab_position(&self, window: WindowId) -> Option<(SlotId, usize)> {
        self.assignments
            .iter()
            .find_map(|(&slot, tabs)| tabs.windows.iter().position(|&id| id == window).map(|index| (slot, index)))
    }

    /// Split the focused slot.
    #[cfg(test)]
    pub fn split_focused(&mut self, arrangement: Arrangement) -> Result<SlotId, LayoutError> {
        self.split_slot(self.focused, arrangement)
    }

    /// Split a slot, focusing it only if the edit succeeds.
    pub fn split_slot(&mut self, slot: SlotId, arrangement: Arrangement) -> Result<SlotId, LayoutError> {
        let new_slot = SlotId(self.next_slot);
        if !self.tree.split_slot(slot, arrangement, new_slot)? {
            return Err(LayoutError::SlotNotFound(slot));
        }
        self.focused = slot;
        self.next_slot += 1;
        Ok(new_slot)
    }

    #[must_use]
    pub fn geometry(&self, bounds: Rect) -> LayoutGeometry {
        LayoutGeometry::new(&self.tree, bounds, None)
    }

    #[cfg(test)]
    #[must_use]
    pub fn tree(&self) -> &Node {
        &self.tree
    }
}

/// Slot rectangles and dividers projected onto the same work area in one traversal.
pub struct LayoutGeometry {
    pub bounds: Rect,
    slot_order: Vec<SlotId>,
    pub rectangles: HashMap<SlotId, Rect>,
    pub dividers: Vec<Divider>,
}

impl LayoutGeometry {
    fn new(tree: &Node, bounds: Rect, preview: Option<(&Divider, i32)>) -> Self {
        debug_assert!(tree.validate().is_ok());
        let mut geometry = Self { bounds, slot_order: Vec::new(), rectangles: HashMap::new(), dividers: Vec::new() };
        geometry.collect(tree, bounds, &mut Vec::new(), preview);
        geometry
    }

    fn collect(&mut self, node: &Node, bounds: Rect, path: &mut Vec<usize>, preview: Option<(&Divider, i32)>) {
        match node {
            Node::Leaf { slot } => {
                self.slot_order.push(*slot);
                self.rectangles.insert(*slot, bounds);
            }
            Node::Split { arrangement, children, offsets } => {
                let mut offsets = std::borrow::Cow::Borrowed(offsets.as_slice());
                if let Some((divider, coordinate)) = preview
                    && divider.path == *path
                {
                    // A cancelled or stale preview never changes committed geometry.
                    let _ = divider.resize(offsets.to_mut(), coordinate);
                }
                let rects = split_rects(*arrangement, bounds, &offsets);
                for (boundary, child) in rects.iter().take(offsets.len()).enumerate() {
                    self.dividers.push(Divider {
                        path: path.clone(),
                        boundary,
                        arrangement: *arrangement,
                        bounds,
                        position: match arrangement {
                            Arrangement::Columns => child.x.saturating_add(child.width as i32),
                            Arrangement::Rows => child.y.saturating_add(child.height as i32),
                        },
                    });
                }
                for (index, (child, rect)) in children.iter().zip(rects).enumerate() {
                    path.push(index);
                    self.collect(child, rect, path, preview);
                    path.pop();
                }
            }
        }
    }

    /// Iterate in tree order so overlay windows can be reused across frames.
    pub fn slots(&self) -> impl Iterator<Item = (SlotId, Rect)> + '_ {
        self.slot_order.iter().map(|&slot| (slot, self.rectangles[&slot]))
    }

    pub fn slot_at(&self, x: i32, y: i32) -> Option<SlotId> {
        self.slots().find_map(|(slot, rect)| rect.contains(x, y).then_some(slot))
    }

    /// Prefer the innermost split when multiple dividers meet.
    pub fn divider_at(&self, x: i32, y: i32, radius: u32) -> Option<&Divider> {
        self.dividers.iter().rev().find(|divider| {
            let bounds = divider.bounds;
            if bounds.width == 0 || bounds.height == 0 {
                return false;
            }
            match divider.arrangement {
                Arrangement::Columns => {
                    x.abs_diff(divider.position) <= radius && y >= bounds.y && y.abs_diff(bounds.y) < bounds.height
                }
                Arrangement::Rows => {
                    y.abs_diff(divider.position) <= radius && x >= bounds.x && x.abs_diff(bounds.x) < bounds.width
                }
            }
        })
    }
}

/// Traverses to a child node by following the given path or `None` if the traversal failed.
///
/// # Arguments
/// * `path` - A sequence of indices
fn node_at_path_mut<'a>(mut node: &'a mut Node, path: &[usize]) -> Option<&'a mut Node> {
    for index in path {
        let Node::Split { children, .. } = node else {
            return None;
        };
        node = children.get_mut(*index)?;
    }
    Some(node)
}

/// Child boundaries include the two implicit edges of the parent.
fn child_interval(offsets: &[f64], index: usize) -> (f64, f64) {
    let start = if index == 0 { 0.0 } else { offsets[index - 1] };
    let end = offsets.get(index).copied().unwrap_or(1.0);
    (start, end)
}

fn proportions(offsets: &[f64]) -> impl Iterator<Item = f64> + '_ {
    (0..=offsets.len()).map(|index| {
        let (start, end) = child_interval(offsets, index);
        end - start
    })
}

fn proportions_to_offsets(proportions: &[f64]) -> Vec<f64> {
    assert!(!proportions.is_empty());
    let mut total = 0.0;
    proportions
        .iter()
        .take(proportions.len() - 1)
        .map(|proportion| {
            total += proportion;
            total
        })
        .collect()
}

/// Divides a parent node's rectangle into rectangles belonging to adjacent child nodes.
///
/// # Arguments
/// * `bounds` - The parent's bounds.
/// * `offsets` - The offsets, assumed increasing and between zero and one.
fn split_rects(arrangement: Arrangement, bounds: Rect, offsets: &[f64]) -> Vec<Rect> {
    let span = if arrangement == Arrangement::Columns { bounds.width } else { bounds.height };
    let boundaries = std::iter::once(0)
        .chain(offsets.iter().map(|offset| (f64::from(span) * offset).round() as u32))
        .chain(std::iter::once(span));
    boundaries
        .clone()
        .zip(boundaries.skip(1))
        .map(|(start, end)| match arrangement {
            Arrangement::Columns => {
                Rect::new(bounds.x.saturating_add(start as i32), bounds.y, end - start, bounds.height)
            }
            Arrangement::Rows => Rect::new(bounds.x, bounds.y.saturating_add(start as i32), bounds.width, end - start),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(id: u64) -> Node {
        Node::Leaf { slot: SlotId(id) }
    }

    #[test]
    fn validates_offsets_and_duplicates() {
        let bad_order = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![leaf(1), leaf(2), leaf(3)],
            offsets: vec![0.7, 0.25],
        };
        assert_eq!(bad_order.validate(), Err(LayoutError::InvalidOffsets));
        let duplicate =
            Node::Split { arrangement: Arrangement::Columns, children: vec![leaf(1), leaf(1)], offsets: vec![0.5] };
        assert_eq!(duplicate.validate(), Err(LayoutError::DuplicateSlot(SlotId(1))));

        for offsets in [vec![0.0], vec![0.04], vec![0.96], vec![1.0], vec![f64::NAN], Vec::new()] {
            let invalid = Node::Split { arrangement: Arrangement::Rows, children: vec![leaf(1), leaf(2)], offsets };
            assert_eq!(invalid.validate(), Err(LayoutError::InvalidOffsets));
        }

        let one_child = Node::Split { arrangement: Arrangement::Rows, children: vec![leaf(1)], offsets: Vec::new() };
        assert_eq!(one_child.validate(), Err(LayoutError::InvalidChildCount));
    }

    #[test]
    fn rectangle_rounding_covers_every_pixel_once() {
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![leaf(1), leaf(2), leaf(3)],
            offsets: vec![0.25, 0.70],
        };
        let result = LayoutGeometry::new(&tree, Rect::new(5, 7, 101, 50), None).rectangles;
        assert_eq!(result[&SlotId(1)], Rect::new(5, 7, 25, 50));
        assert_eq!(result[&SlotId(2)], Rect::new(30, 7, 46, 50));
        assert_eq!(result[&SlotId(3)], Rect::new(76, 7, 30, 50));
    }

    #[test]
    fn hit_testing_uses_shared_edges_and_prefers_the_innermost_divider() {
        let mut layout = Layout::new();
        let right = layout.split_focused(Arrangement::Columns).unwrap();
        let bottom = layout.split_slot(right, Arrangement::Rows).unwrap();
        let geometry = layout.geometry(Rect::new(10, 20, 200, 100));
        assert_eq!(geometry.slot_at(109, 70), Some(SlotId(1)));
        assert_eq!(geometry.slot_at(110, 69), Some(right));
        assert_eq!(geometry.slot_at(110, 70), Some(bottom));
        assert_eq!(geometry.slot_at(210, 70), None);
        assert_eq!(geometry.slot_at(110, 120), None);
        assert_eq!(geometry.divider_at(110, 70, 6).unwrap().arrangement, Arrangement::Rows);
        assert_eq!(geometry.divider_at(109, 70, 6).unwrap().arrangement, Arrangement::Columns);
        assert!(geometry.divider_at(100, 70, 6).is_none());
    }

    #[test]
    fn resizing_a_preview_preserves_the_exact_original_offset_until_committed() {
        let mut layout = Layout::new();
        let right = layout.split_focused(Arrangement::Columns).unwrap();
        layout.split_slot(right, Arrangement::Rows).unwrap();
        let bounds = Rect::new(0, 0, 101, 101);
        let divider = &layout.geometry(bounds).dividers[1];
        let preview = layout.preview_resize(bounds, divider, 65);
        assert_eq!(preview.rectangles[&right].height, 65);
        // A round trip through the original 51px divider position would lose the 50% split.
        assert_eq!(layout.geometry(Rect::new(0, 0, 200, 200)).rectangles[&right].height, 100);
        layout.resize_divider(divider, 65).unwrap();
        assert_eq!(preview.rectangles, layout.geometry(bounds).rectangles);
    }

    #[test]
    fn mixed_edits_keep_a_valid_tree_and_cover_every_pixel_once() {
        // Fixed seed so any failing sequence is reproducible.
        let mut seed = 0xc0ffee_u32;
        let mut pick = |count: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % count
        };
        let bounds = Rect::new(7, 13, 47, 31);
        let mut layout = Layout::new();
        let mut geometry = layout.geometry(bounds);

        for step in 0..512 {
            let slots = layout.tree().slots();
            let slot = slots[pick(slots.len())];
            match pick(3) {
                0 if slots.len() > 1 => {
                    layout.remove_slot(slot).unwrap();
                }
                1 if !geometry.dividers.is_empty() => {
                    let divider = &geometry.dividers[pick(geometry.dividers.len())];
                    // Deeply nested splits can round down to zero pixels.
                    if divider.bounds.width > 0 && divider.bounds.height > 0 {
                        layout.resize_divider(divider, pick(80) as i32 - 10).unwrap();
                    }
                }
                _ => {
                    let axis = [Arrangement::Columns, Arrangement::Rows][pick(2)];
                    let result = layout.split_slot(slot, axis);
                    assert!(matches!(result, Ok(_) | Err(LayoutError::CannotSplit)), "step {step}: {result:?}");
                }
            }

            layout.tree().validate().unwrap();
            geometry = layout.geometry(bounds);
            let mut covered = vec![false; (bounds.width * bounds.height) as usize];
            for (_, rect) in geometry.slots() {
                let left = (rect.x - bounds.x) as u32;
                let top = (rect.y - bounds.y) as u32;
                assert!(left + rect.width <= bounds.width && top + rect.height <= bounds.height, "step {step}");
                for y in top..top + rect.height {
                    for x in left..left + rect.width {
                        let pixel = &mut covered[(y * bounds.width + x) as usize];
                        assert!(!*pixel, "overlap at ({x}, {y}) on step {step}");
                        *pixel = true;
                    }
                }
            }
            assert!(covered.into_iter().all(|pixel| pixel), "gap on step {step}");
        }
    }

    #[test]
    fn focus_moves_between_structurally_adjacent_subtrees() {
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![
                Node::Split { arrangement: Arrangement::Rows, children: vec![leaf(1), leaf(2)], offsets: vec![0.5] },
                leaf(3),
                leaf(4),
            ],
            offsets: vec![1.0 / 3.0, 2.0 / 3.0],
        };
        let mut layout = Layout::from_tree(tree).unwrap();
        let bounds = Rect::new(0, 0, 300, 200);

        for (source, direction, destination) in [
            (SlotId(1), Direction::Down, Some(SlotId(2))),
            (SlotId(1), Direction::Right, Some(SlotId(3))),
            (SlotId(2), Direction::Up, Some(SlotId(1))),
            (SlotId(2), Direction::Right, Some(SlotId(3))),
            (SlotId(3), Direction::Left, Some(SlotId(1))),
            (SlotId(3), Direction::Right, Some(SlotId(4))),
            (SlotId(3), Direction::Up, None),
            (SlotId(3), Direction::Down, None),
            (SlotId(4), Direction::Left, Some(SlotId(3))),
            (SlotId(4), Direction::Up, None),
            (SlotId(4), Direction::Down, None),
        ] {
            layout.focus_slot(source).unwrap();
            assert_eq!(layout.focus_direction(direction, &layout.geometry(bounds)), destination.is_some());
            assert_eq!(layout.focused, destination.unwrap_or(source));
        }
    }

    #[test]
    fn focus_uses_geometry_to_enter_an_adjacent_subtree() {
        let rows = |top, bottom| Node::Split {
            arrangement: Arrangement::Rows,
            children: vec![leaf(top), leaf(bottom)],
            offsets: vec![0.4],
        };
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![rows(1, 2), rows(3, 4)],
            offsets: vec![0.5],
        };
        let mut layout = Layout::from_tree(tree).unwrap();
        let bounds = Rect::new(0, 0, 200, 200);

        for (source, direction, destination) in [
            (SlotId(1), Direction::Right, SlotId(3)),
            (SlotId(2), Direction::Right, SlotId(4)),
            (SlotId(3), Direction::Left, SlotId(1)),
            (SlotId(4), Direction::Left, SlotId(2)),
        ] {
            layout.focus_slot(source).unwrap();
            assert!(layout.focus_direction(direction, &layout.geometry(bounds)));
            assert_eq!(layout.focused, destination);
        }
    }

    #[test]
    fn same_arrangement_splits_become_n_ary() {
        let mut layout = Layout::new();
        layout.split_focused(Arrangement::Columns).unwrap();
        layout.split_focused(Arrangement::Columns).unwrap();
        let Node::Split { children, offsets, .. } = layout.tree() else { panic!("expected split") };
        assert_eq!(children.len(), 3);
        assert_eq!(offsets, &[0.25, 0.5]);
    }

    #[test]
    fn splitting_does_not_create_a_proportion_below_the_minimum() {
        let mut layout = Layout::new();
        for _ in 0..4 {
            layout.split_focused(Arrangement::Columns).unwrap();
        }

        assert_eq!(layout.split_focused(Arrangement::Columns), Err(LayoutError::CannotSplit));
        let Node::Split { offsets, .. } = layout.tree() else { panic!("expected split") };
        assert!(proportions(offsets).all(|proportion| proportion >= MIN_PROPORTION));

        let divider = layout.geometry(Rect::new(0, 0, 1000, 500)).dividers.remove(0);
        layout.resize_divider(&divider, 10).unwrap();
    }

    #[test]
    fn removing_a_row_merges_columns_when_they_fit_and_preserves_other_boundaries() {
        let mut layout = Layout::new();
        let right = layout.split_focused(Arrangement::Columns).unwrap();
        let middle = layout.split_focused(Arrangement::Columns).unwrap();
        let bottom = layout.split_slot(middle, Arrangement::Rows).unwrap();
        let inner = layout.split_slot(middle, Arrangement::Columns).unwrap();
        layout.remove_slot(bottom).unwrap();
        let Node::Split { offsets, .. } = layout.tree() else { panic!("expected columns") };
        assert_eq!(offsets, &[0.25, 0.375, 0.5]);
        assert_eq!(layout.tree().slots(), [SlotId(1), middle, inner, right]);
    }

    #[test]
    fn removing_a_row_keeps_its_small_nested_columns_resizable() {
        let mut layout = Layout::new();
        for _ in 0..4 {
            layout.split_focused(Arrangement::Columns).unwrap();
        }
        let bottom = layout.split_focused(Arrangement::Rows).unwrap();
        layout.split_focused(Arrangement::Columns).unwrap();
        layout.remove_slot(bottom).unwrap();

        let bounds = Rect::new(0, 0, 1920, 1080);
        let divider = layout.geometry(bounds).dividers.into_iter().find(|d| d.position == 60).unwrap();
        layout.resize_divider(&divider, 72).unwrap();
        assert_eq!(layout.geometry(bounds).rectangles[&SlotId(1)].width, 72);
        layout.tree().validate().unwrap();
    }

    #[test]
    fn a_divider_between_two_minimum_width_children_stays_put() {
        let mut layout = Layout::from_tree(Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![leaf(1), leaf(2), leaf(3), leaf(4)],
            offsets: vec![0.5, 0.55, 0.6],
        })
        .unwrap();
        let bounds = Rect::new(0, 0, 1000, 500);
        let divider = &layout.geometry(bounds).dividers[1];
        layout.resize_divider(divider, 580).unwrap();
        assert_eq!(layout.geometry(bounds).dividers[1].position, 550);
    }

    #[test]
    fn removing_empty_slot_preserves_other_assignments() {
        let mut layout = Layout::new();
        let second = layout.split_focused(Arrangement::Columns).unwrap();
        layout.place_window(WindowId(10), SlotId(1)).unwrap();
        layout.remove_slot(second).unwrap();
        assert_eq!(layout.assignment(SlotId(1)), Some(WindowId(10)));
        assert_eq!(layout.tree().slots(), vec![SlotId(1)]);
    }

    #[test]
    fn last_slot_cannot_be_removed() {
        let mut layout = Layout::new();
        assert_eq!(layout.remove_slot(SlotId(1)), Err(LayoutError::CannotRemoveLastSlot));
    }

    #[test]
    fn new_windows_prefer_the_requested_empty_leaf_then_use_tree_order() {
        let mut layout = Layout::new();
        layout.split_focused(Arrangement::Columns).unwrap();
        let third = layout.split_focused(Arrangement::Columns).unwrap();

        assert_eq!(layout.assign_to_empty(WindowId(10), Some(third)), Some(third));
        assert_eq!(layout.assign_to_empty(WindowId(20), Some(third)), Some(SlotId(1)));
        assert_eq!(layout.assign_to_empty(WindowId(30), Some(SlotId(999))), Some(SlotId(2)));
        assert_eq!(layout.assign_to_empty(WindowId(40), None), None);
        assert_eq!(layout.assignment(third), Some(WindowId(10)));
        assert_eq!(layout.assignment(SlotId(1)), Some(WindowId(20)));
        assert_eq!(layout.assignment(SlotId(2)), Some(WindowId(30)));
        assert_eq!(layout.slot_for_window(WindowId(40)), None);
    }

    #[test]
    fn removing_middle_child_renormalizes_remaining_proportions() {
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![leaf(1), leaf(2), leaf(3)],
            offsets: vec![0.25, 0.5],
        };
        let mut layout = Layout::from_tree(tree).unwrap();
        layout.remove_slot(SlotId(2)).unwrap();
        let Node::Split { children, offsets, .. } = layout.tree() else { panic!("expected split") };
        assert_eq!(children, &vec![leaf(1), leaf(3)]);
        assert!((offsets[0] - 1.0 / 3.0).abs() < f64::EPSILON);
    }

    #[test]
    fn nested_geometry_has_no_overlap_at_shared_edges() {
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![
                leaf(1),
                Node::Split { arrangement: Arrangement::Rows, children: vec![leaf(2), leaf(3)], offsets: vec![0.4] },
            ],
            offsets: vec![0.3],
        };
        let rectangles = LayoutGeometry::new(&tree, Rect::new(0, 0, 100, 101), None).rectangles;
        assert_eq!(rectangles[&SlotId(1)], Rect::new(0, 0, 30, 101));
        assert_eq!(rectangles[&SlotId(2)], Rect::new(30, 0, 70, 40));
        assert_eq!(rectangles[&SlotId(3)], Rect::new(30, 40, 70, 61));
    }

    #[test]
    fn explicit_placement_swaps_assigned_windows_and_evicts_for_floating() {
        let mut layout = Layout::new();
        let second = layout.split_focused(Arrangement::Columns).unwrap();
        layout.place_window(WindowId(10), SlotId(1)).unwrap();
        layout.place_window(WindowId(20), second).unwrap();
        assert_eq!(layout.place_window(WindowId(10), second).unwrap(), None);
        assert_eq!(layout.assignment(SlotId(1)), Some(WindowId(20)));
        assert_eq!(layout.assignment(second), Some(WindowId(10)));
        assert_eq!(layout.place_window(WindowId(30), second).unwrap(), Some(WindowId(10)));
        assert_eq!(layout.slot_for_window(WindowId(10)), None);
    }

    #[test]
    fn divider_resize_and_leaf_removal_work_for_n_ary_split() {
        let tree = Node::Split {
            arrangement: Arrangement::Columns,
            children: vec![leaf(1), leaf(2), leaf(3)],
            offsets: vec![0.25, 0.7],
        };
        let mut layout = Layout::from_tree(tree).unwrap();
        layout.place_window(WindowId(20), SlotId(2)).unwrap();
        let dividers = layout.geometry(Rect::new(0, 0, 1000, 500)).dividers;
        layout.resize_divider(&dividers[0], 300).unwrap();
        let Node::Split { offsets, .. } = layout.tree() else { panic!("expected split") };
        assert_eq!(offsets[0], 0.3);
        assert_eq!(layout.remove_slot(SlotId(2)).unwrap(), vec![WindowId(20)]);
        assert_eq!(layout.tree().slots(), vec![SlotId(1), SlotId(3)]);
    }

    #[test]
    fn reorder_cycle_and_remove_tabs_without_changing_slots() {
        let mut layout = Layout::new();
        let slot = layout.focused_slot();
        let [a, b, c] = [1, 2, 3].map(WindowId);
        for id in [a, b, c] {
            layout.move_tab(id, slot, None).unwrap();
        }
        assert_eq!(layout.cycle_tab(slot, true), Some(a));
        layout.activate(a);
        assert_eq!(layout.cycle_tab(slot, false), Some(c));
        layout.move_tab(a, slot, Some(2)).unwrap();
        assert_eq!(layout.tabs(slot), &[b, c, a]);
        layout.remove_window(c);
        assert_eq!(layout.focused_window(), Some(a));
        layout.remove_window(a);
        assert_eq!(layout.focused_window(), Some(b));
        assert_eq!(layout.cycle_tab(slot, true), None);
        layout.remove_window(b);
        assert!(layout.tabs(slot).is_empty());
        assert_eq!(layout.focused_slot(), slot);
    }

    #[test]
    fn swap_preserves_inactive_tabs_and_group_positions() {
        let mut layout = Layout::new();
        let left = layout.focused_slot();
        let right = layout.split_focused(Arrangement::Columns).unwrap();
        let [a, b, c, d, e] = [1, 2, 3, 4, 5].map(WindowId);
        for id in [a, b, c] {
            layout.move_tab(id, left, None).unwrap();
        }
        for id in [d, e] {
            layout.move_tab(id, right, None).unwrap();
        }
        layout.activate(d);
        layout.activate(b);
        layout.place_window(b, right).unwrap();
        assert_eq!(layout.tabs(left), &[a, d, c]);
        assert_eq!(layout.tabs(right), &[b, e]);
        assert_eq!(layout.assignment(left), Some(d));
        assert_eq!(layout.focused_window(), Some(b));
        layout.move_tab(b, left, None).unwrap();
        assert_eq!(layout.assignment(right), Some(e));
        assert_eq!(layout.remove_slot(left).unwrap(), [a, d, c, b]);
    }

    #[test]
    fn invalid_tab_drop_leaves_source_unchanged() {
        let mut layout = Layout::new();
        let slot = layout.focused_slot();
        layout.move_tab(WindowId(1), slot, None).unwrap();
        assert!(layout.move_tab(WindowId(1), SlotId(42), None).is_err());
        assert_eq!(layout.tabs(slot), &[WindowId(1)]);
        assert_eq!(layout.focused_window(), Some(WindowId(1)));
    }
}
