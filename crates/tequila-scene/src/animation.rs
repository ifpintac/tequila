//! A product turning over frames: a turntable, or a keyed spin; and a
//! product coming apart: an exploded view.
//!
//! The product's turn ([`ProductTurn`](crate::studio::ProductTurn)) keyed
//! at frames and interpolated between them. A Studio's view is already a
//! turn of the product; an animation is the same turn over time, so a
//! frame is rendered as a view is - the product turned
//! ([`crate::studio::turn_product`]), nothing else moved.
//!
//! An exploded view ([`Explode`]) is the same idea for an assembly's
//! parts: each part has a move of its own, how far it goes when the
//! product is fully apart, and keys say how far apart it is at a frame.
//! Showing an amount ([`crate::Command::ExplodeProduct`]) moves each part
//! by the difference from what it was moved before ([`Exploded`]), as a
//! turn is, so reassembling puts every part back where it stood and leaves
//! the tree, and any edit made in between, as it was.

use crate::tree::NodeId;
use crate::SceneDocument;
use tequila_core::math::Vec3;

/// How a turn goes from one key to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Interpolation {
    /// At an even rate: a turntable.
    #[default]
    Linear,
    /// Starting and stopping gently.
    Ease,
}

impl Interpolation {
    pub fn key(&self) -> &'static str {
        match self {
            Interpolation::Linear => "linear",
            Interpolation::Ease => "ease",
        }
    }

    pub fn from_key(key: &str) -> Option<Interpolation> {
        match key {
            "linear" => Some(Interpolation::Linear),
            "ease" => Some(Interpolation::Ease),
            _ => None,
        }
    }
}

/// The product's turn at one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TurnKey {
    pub frame: u32,
    /// Radians, as [`ProductTurn::yaw`](crate::studio::ProductTurn::yaw).
    pub product_yaw: f32,
}

/// Frames of the product turning.
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    /// How many frames, numbered from 0.
    pub frames: u32,
    /// Frames a second, for whoever puts the frames together.
    pub fps: f32,
    /// The turn at some frames. Between two it is interpolated; before the
    /// first and after the last it holds.
    pub keys: Vec<TurnKey>,
    pub interpolation: Interpolation,
    /// The parts coming apart over the same frames; `None`, they stay
    /// together.
    pub explode: Option<Explode>,
}

/// How far apart the product is at one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExplodeKey {
    pub frame: u32,
    /// 0 together, 1 each part as far as its move takes it.
    pub amount: f32,
}

/// One part's way out of the product.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PartMove {
    pub node: NodeId,
    /// Where it goes when the product is fully apart, in the node's own
    /// axes and units - the space its mesh and its pivot are in - so the
    /// move turns with the product and with whatever it hangs from.
    pub offset: Vec3,
}

/// An assembly coming apart and going back together over frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Explode {
    /// Each part that moves, and how far.
    pub moves: Vec<PartMove>,
    /// How far apart at some frames; interpolated between, held outside.
    pub keys: Vec<ExplodeKey>,
    pub interpolation: Interpolation,
}

/// How an exploded view lays its parts out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// Out from the assembly's middle, each part as far as it is from it.
    #[default]
    Outward,
    /// Along one of the world's axes, in the order the parts stand on it.
    X,
    Y,
    Z,
}

impl Direction {
    fn axis(self) -> Option<Vec3> {
        match self {
            Direction::Outward => None,
            Direction::X => Some(Vec3::X),
            Direction::Y => Some(Vec3::Y),
            Direction::Z => Some(Vec3::Z),
        }
    }
}

/// What the product has been moved apart by: the amount shown, and the
/// moves it was shown with. Kept in the document, as the product's turn is,
/// so that showing another amount - or putting it back together - moves
/// each part by the difference, even after the exploded view was replaced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Exploded {
    pub amount: f32,
    pub moves: Vec<PartMove>,
}

impl Exploded {
    /// Together: nothing moved.
    pub fn is_together(&self) -> bool {
        self.amount == 0.0 || self.moves.is_empty()
    }
}

/// `keys` at `frame`: held before the first and after the last, and
/// interpolated between. `None` with no keys.
fn value_at(keys: impl Iterator<Item = (u32, f32)>, frame: u32, interpolation: Interpolation) -> Option<f32> {
    let mut keys: Vec<(u32, f32)> = keys.collect();
    // Stable, so two keys on one frame keep their order.
    keys.sort_by_key(|k| k.0);
    let first = *keys.first()?;
    if frame <= first.0 {
        return Some(first.1);
    }
    for pair in keys.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        if frame <= to.0 {
            let span = to.0.saturating_sub(from.0).max(1) as f32;
            let mut t = (frame - from.0) as f32 / span;
            if interpolation == Interpolation::Ease {
                t = t * t * (3.0 - 2.0 * t);
            }
            return Some(from.1 + (to.1 - from.1) * t);
        }
    }
    keys.last().map(|k| k.1)
}

impl Animation {
    /// A turntable: `frames` frames turning the product through `degrees`,
    /// the frame after the last where the first began - so 36 frames of
    /// 360 degrees are ten apart, and none is the same as another.
    pub fn turntable(frames: u32, fps: f32, degrees: f32) -> Animation {
        let frames = frames.max(1);
        Animation {
            frames,
            fps,
            keys: vec![
                TurnKey { frame: 0, product_yaw: 0.0 },
                TurnKey { frame: frames, product_yaw: degrees.to_radians() },
            ],
            interpolation: Interpolation::Linear,
            explode: None,
        }
    }

    /// An exploded view: `frames` frames of `explode`'s parts coming apart,
    /// eased, from together at the first frame to fully apart at the last;
    /// with `back`, apart at the middle and together again at the last.
    /// The product does not turn.
    pub fn exploded(frames: u32, fps: f32, moves: Vec<PartMove>, back: bool) -> Animation {
        let frames = frames.max(1);
        let last = frames - 1;
        let keys = if back {
            vec![
                ExplodeKey { frame: 0, amount: 0.0 },
                ExplodeKey { frame: last / 2, amount: 1.0 },
                ExplodeKey { frame: last, amount: 0.0 },
            ]
        } else {
            vec![ExplodeKey { frame: 0, amount: 0.0 }, ExplodeKey { frame: last, amount: 1.0 }]
        };
        Animation {
            frames,
            fps,
            keys: Vec::new(),
            interpolation: Interpolation::Linear,
            explode: Some(Explode { moves, keys, interpolation: Interpolation::Ease }),
        }
    }

    /// The product's turn at `frame`. `None` with no keys.
    pub fn yaw_at(&self, frame: u32) -> Option<f32> {
        value_at(self.keys.iter().map(|k| (k.frame, k.product_yaw)), frame, self.interpolation)
    }

    /// How far apart the product is at `frame`. `None` without an exploded
    /// view, or one with no keys.
    pub fn amount_at(&self, frame: u32) -> Option<f32> {
        let explode = self.explode.as_ref()?;
        value_at(explode.keys.iter().map(|k| (k.frame, k.amount)), frame, explode.interpolation)
    }

    /// What shows frame `frame`: the product turned to its angle and its
    /// parts as far apart as they are then, each as one command. Each is a
    /// pose, not a step - it says where things are, not how far to move
    /// them - so a frame comes out the same whichever was shown before it.
    pub fn pose(&self, frame: u32) -> Vec<crate::Command> {
        let mut out = Vec::new();
        if let Some(yaw) = self.yaw_at(frame) {
            out.push(crate::Command::TurnProduct { yaw });
        }
        if let Some(amount) = self.amount_at(frame) {
            out.push(crate::Command::ExplodeProduct { amount });
        }
        out
    }

    /// The frames `first` to `last`, as far as there are any.
    pub fn range(&self, first: u32, last: u32) -> std::ops::RangeInclusive<u32> {
        let end = self.frames.saturating_sub(1);
        first.min(end)..=last.min(end)
    }
}

/// The product to take apart when nothing is selected: its top nodes, less
/// what was put there to stage it. A backdrop or a wall is never part of a
/// product; another added shape - a plane it stands on, a disc - is only
/// when there is nothing else.
fn staged_product(document: &SceneDocument) -> Vec<NodeId> {
    let shape = |id: NodeId| document.tree.get(id).and_then(|n| n.shape).map(|s| s.shape);
    let mut roots = crate::studio::product_roots(document);
    roots.retain(|&id| !shape(id).is_some_and(|s| s.is_backdrop()));
    if roots.iter().any(|&id| shape(id).is_none()) {
        roots.retain(|&id| shape(id).is_none());
    }
    roots
}

/// The parts an exploded view moves, from what is selected: the nodes
/// themselves when several are, or the product's top nodes when none is
/// ([`staged_product`]: a backdrop is no part of it); and while that is one
/// node holding others, what it holds - an assembly comes apart into its own
/// parts and sub-assemblies, each of which moves whole, so the tree is never
/// changed. Lights, cutaways and a studio's own lights never move.
pub fn parts_to_explode(document: &SceneDocument, selected: &[NodeId]) -> Vec<NodeId> {
    use crate::tree::NodeKind;
    let movable = |id: &NodeId| {
        document.tree.get(*id).is_some_and(|n| {
            !matches!(n.kind, NodeKind::Light { .. } | NodeKind::Cutaway { .. }) && !n.metadata.contains_key(crate::studio::STUDIO_LIGHTS)
        })
    };
    let mut parts: Vec<NodeId> = if selected.is_empty() { staged_product(document) } else { selected.to_vec() };
    parts.retain(movable);
    // A node inside another chosen one moves with it.
    let chosen = parts.clone();
    parts.retain(|&id| !chosen.iter().any(|&other| other != id && document.tree.is_descendant_of(id, other)));
    while let [only] = parts[..] {
        let children: Vec<NodeId> = document.tree.get(only).map(|n| n.children.clone()).unwrap_or_default().into_iter().filter(movable).collect();
        if children.is_empty() {
            break;
        }
        parts = children;
    }
    parts
}

/// A box round what each of `ids` holds: all of it, and only what is shown.
fn boxes_of(document: &SceneDocument, ids: &[NodeId]) -> Vec<(tequila_core::math::Aabb, tequila_core::math::Aabb)> {
    use tequila_core::math::Aabb;
    let index: std::collections::BTreeMap<NodeId, usize> = ids.iter().enumerate().map(|(at, &id)| (id, at)).collect();
    let mut boxes = vec![(Aabb::EMPTY, Aabb::EMPTY); ids.len()];
    let placed = document.placements();
    for node in document.tree.iter() {
        let crate::tree::NodeKind::Part { mesh } = node.kind else { continue };
        let Some(mesh) = document.geometry.get(mesh) else { continue };
        let bounds = mesh.bounds().transformed(&placed.world(node.id));
        let mut above = Some(node.id);
        while let Some(id) = above {
            if let Some(&at) = index.get(&id) {
                boxes[at].0.extend(&bounds);
                if placed.shown(node.id) {
                    boxes[at].1.extend(&bounds);
                }
            }
            above = document.tree.get(id).and_then(|n| n.parent);
        }
    }
    boxes
}

/// Each of `parts`' moves for an exploded view, worked out from where
/// their geometry stands. The largest part - a housing, a base - stays
/// where it is, and the others move away from its middle: outward, each
/// along the line from that middle to its own; along an axis, only that
/// way. The part farthest out goes `spread` times the assembly's size and
/// the others in proportion, so their order is kept and none passes
/// another. When every part's middle is in one place - rings on one axle -
/// they are spaced out evenly instead, along the axis (Y outward), in the
/// order given. Parts with no geometry do not move.
///
/// Only what is shown decides any of that: a hidden part, such as another
/// variant's, moves as it would beside the shown ones, and is where it
/// belongs if it is shown while the product is apart.
///
/// Where there is a floor and a part would go through it, the whole product
/// rises as it comes apart, by just enough that its lowest part ends on the
/// floor: under it, the parts were missing from the render.
pub fn plan_moves(document: &SceneDocument, parts: &[NodeId], direction: Direction, spread: f32) -> Vec<PartMove> {
    use tequila_core::math::Aabb;
    let usable = |b: &Aabb| !b.is_empty() && b.center().is_finite();
    // Each part with a box to lay out by, and whether it is shown.
    let boxes: Vec<(NodeId, Aabb, bool)> = parts
        .iter()
        .zip(boxes_of(document, parts))
        .filter_map(|(&id, (all, shown))| if usable(&shown) { Some((id, shown, true)) } else { usable(&all).then_some((id, all, false)) })
        .collect();
    let shown = || boxes.iter().enumerate().filter(|(_, (_, _, shown))| *shown).map(|(index, (_, b, _))| (index, b));
    if shown().count() < 2 || !spread.is_finite() {
        return Vec::new();
    }
    let mut whole = Aabb::EMPTY;
    for (_, b) in shown() {
        whole.extend(b);
    }
    let size = whole.diagonal().length();
    // The first of the largest, so a tie goes the same way every time.
    let mut anchor: Option<(usize, &Aabb)> = None;
    for (index, b) in shown() {
        if anchor.is_none_or(|(_, largest)| b.diagonal().length() > largest.diagonal().length()) {
            anchor = Some((index, b));
        }
    }
    let Some((anchor, largest)) = anchor else { return Vec::new() };
    let middle = largest.center();
    let along = |d: Vec3| match direction.axis() {
        Some(axis) => axis * d.dot(axis),
        None => d,
    };
    let reach = shown().map(|(_, b)| along(b.center() - middle).length()).fold(0.0f32, f32::max);
    let spaced = reach <= size * 1e-4;
    let others = (shown().count() - 1) as f32;
    let mut rank = 0.0;
    // Where each goes, in the world.
    let mut moves: Vec<(NodeId, Vec3)> = Vec::new();
    let mut lowest = whole.min.y;
    for (index, (id, b, shown)) in boxes.iter().enumerate() {
        if index == anchor {
            continue;
        }
        let world = if spaced {
            // Evenly, the last a spread away.
            if *shown {
                rank += 1.0;
            }
            direction.axis().unwrap_or(Vec3::Y) * (spread * size * rank / others)
        } else {
            along(b.center() - middle) * (spread * size / reach)
        };
        if *shown {
            lowest = lowest.min(b.min.y + world.y);
        }
        moves.push((*id, world));
    }

    if let Some(floor) = floor_under(document, whole.min.y) {
        let lift = floor - lowest;
        // Not for a hair's breadth: a rounding is no part gone through.
        if lift > size * 1e-5 {
            // The product's top nodes, so that what was not chosen to come
            // apart rises with what was; and those of parts chosen by hand
            // from outside it.
            let mut roots = staged_product(document);
            for &part in parts {
                let mut top = part;
                while let Some(parent) = document.tree.get(top).and_then(|n| n.parent) {
                    top = parent;
                }
                if !roots.contains(&top) {
                    roots.push(top);
                }
            }
            for root in roots {
                let up = Vec3::Y * lift;
                match moves.iter_mut().find(|(id, _)| *id == root) {
                    Some((_, world)) => *world += up,
                    None => moves.push((root, up)),
                }
            }
        }
    }

    // Each move as the node's own axes see it: its world transform carries
    // a vector in its own space into the world.
    let placed = document.placements();
    moves
        .into_iter()
        .filter_map(|(node, world)| {
            let offset = placed.world(node).inverse.transform_vector(world);
            (offset.is_finite() && offset != Vec3::ZERO).then_some(PartMove { node, offset })
        })
        .collect()
}

/// How low the product's parts may go, for one whose lowest point is at
/// `lowest`: the floor (at zero), or a backdrop it stands on; or `lowest`
/// itself when it already reaches below. `None` with nothing under it.
fn floor_under(document: &SceneDocument, lowest: f32) -> Option<f32> {
    let placed = document.placements();
    let backdrop = document.tree.iter().any(|n| n.shape.is_some_and(|s| s.shape == crate::shapes::Shape::Backdrop) && placed.shown(n.id));
    if backdrop {
        Some(lowest)
    } else {
        document.environment.ground.enabled.then(|| lowest.min(0.0))
    }
}

/// Show the product `amount` apart with `moves`, from as far apart as
/// `document.exploded` says it is: each part moved, in its own axes, by
/// the difference. Returns the transforms it changed, as they were.
pub(crate) fn explode_product(document: &mut SceneDocument, amount: f32, moves: &[PartMove]) -> Vec<(NodeId, tequila_core::math::Transform)> {
    use std::collections::BTreeMap;
    let mut by: BTreeMap<NodeId, Vec3> = BTreeMap::new();
    let shown = std::mem::take(&mut document.exploded);
    for m in &shown.moves {
        *by.entry(m.node).or_insert(Vec3::ZERO) -= m.offset * shown.amount;
    }
    for m in moves {
        *by.entry(m.node).or_insert(Vec3::ZERO) += m.offset * amount;
    }
    let mut before = Vec::new();
    for (id, step) in by {
        if step == Vec3::ZERO {
            continue;
        }
        let Ok(node) = document.tree.get_mut(id) else { continue };
        let moved = node.transform.matrix * tequila_core::math::Mat4::translation(step);
        if let Some(transform) = tequila_core::math::Transform::from_matrix(moved) {
            before.push((id, node.transform));
            node.transform = transform;
        }
    }
    document.exploded = if amount == 0.0 || moves.is_empty() {
        Exploded::default()
    } else {
        // Only the moves of parts still in the tree: one deleted since has
        // nothing to put back.
        Exploded { amount, moves: moves.iter().copied().filter(|m| document.tree.contains(m.node)).collect() }
    };
    before
}

/// Forget the moves of `nodes`, which something has put back where they
/// stand together - an update of the model placing them where the file
/// says - so that showing another amount moves them from there, and
/// putting the product together leaves them there.
pub(crate) fn forget_moves(document: &mut SceneDocument, nodes: &std::collections::BTreeSet<NodeId>) {
    if document.exploded.is_together() || nodes.is_empty() {
        return;
    }
    document.exploded.moves.retain(|m| !nodes.contains(&m.node));
    if document.exploded.is_together() {
        document.exploded = Exploded::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame N of a turntable all the way round in 36 frames has the
    /// product turned N times ten degrees, and the last is a step short of
    /// the first.
    #[test]
    fn a_turntable_turns_ten_degrees_a_frame() {
        let turntable = Animation::turntable(36, 24.0, 360.0);
        for frame in 0..36 {
            let yaw = turntable.yaw_at(frame).unwrap().to_degrees();
            assert!((yaw - frame as f32 * 10.0).abs() < 1e-3, "frame {frame} at {yaw} degrees");
        }
        assert_eq!(turntable.range(0, 100), 0..=35);
    }

    /// Showing a frame turns the product by its angle, and nothing else;
    /// one undo turns it back.
    #[test]
    fn a_frame_turns_the_product_by_its_angle() {
        let mut document = crate::demo::demo_document(crate::demo::DemoMaterial::Plastic, 0.2);
        let turntable = Animation::turntable(36, 24.0, 360.0);
        let mut bus = crate::CommandBus::new();
        bus.apply(&mut document, crate::Command::TurnProduct { yaw: turntable.yaw_at(9).unwrap() }).unwrap();
        assert!((document.product_turn.yaw.to_degrees() - 90.0).abs() < 1e-3, "{}", document.product_turn.yaw.to_degrees());
        bus.undo(&mut document).unwrap();
        assert_eq!(document.product_turn, crate::studio::ProductTurn::default());
    }

    /// Eased, a turn starts and stops gently and passes the middle at the
    /// middle; keys hold before the first and after the last.
    #[test]
    fn an_eased_turn_starts_and_stops_gently() {
        let spin = Animation {
            frames: 30,
            fps: 30.0,
            keys: vec![TurnKey { frame: 20, product_yaw: 1.0 }, TurnKey { frame: 10, product_yaw: 0.0 }],
            interpolation: Interpolation::Ease,
            explode: None,
        };
        assert_eq!(spin.yaw_at(0), Some(0.0));
        assert_eq!(spin.yaw_at(29), Some(1.0));
        assert!((spin.yaw_at(15).unwrap() - 0.5).abs() < 1e-6);
        assert!(spin.yaw_at(11).unwrap() < 0.1 / 3.0, "an eased turn leapt off its key");
        assert_eq!(Animation { keys: Vec::new(), ..spin }.yaw_at(3), None);
    }

    // ---- Exploded views -------------------------------------------------

    use crate::{Command, CommandBus};
    use tequila_core::math::Transform;

    fn id(document: &SceneDocument, name: &str) -> NodeId {
        document.tree.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name}")).id
    }

    fn transforms(document: &SceneDocument) -> Vec<(NodeId, Transform)> {
        document.tree.iter().map(|n| (n.id, n.transform)).collect()
    }

    fn centre(document: &SceneDocument, name: &str) -> Vec3 {
        let mesh_bounds = |mesh| document.geometry.get(mesh).map(|m| m.bounds());
        document.tree.bounds(id(document, name), &mesh_bounds).center()
    }

    fn close(a: &[(NodeId, Transform)], b: &[(NodeId, Transform)], tolerance: f32) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|((i, x), (j, y))| {
                i == j && (0..4).all(|r| (0..4).all(|c| (x.matrix.m[r][c] - y.matrix.m[r][c]).abs() <= tolerance))
            })
    }

    /// The assembly with an exploded view of its parts made, as the
    /// Snapshots tab makes it.
    fn exploding(direction: Direction, back: bool) -> SceneDocument {
        let mut document = crate::demo::small_assembly();
        let parts = parts_to_explode(&document, &[]);
        let moves = plan_moves(&document, &parts, direction, 0.5);
        let animation = Animation::exploded(25, 24.0, moves, back);
        CommandBus::new().apply(&mut document, Command::SetAnimation { animation: Some(Box::new(animation)) }).unwrap();
        document
    }

    /// With nothing selected, the product's one top node is opened up: its
    /// parts and its sub-assembly come apart, the light does not, and a
    /// part inside a chosen sub-assembly moves with it rather than alone.
    #[test]
    fn an_assembly_comes_apart_into_its_own_parts_and_sub_assemblies() {
        let document = crate::demo::small_assembly();
        let names = |ids: Vec<NodeId>| ids.iter().map(|&i| document.tree.get(i).unwrap().name.clone()).collect::<Vec<_>>();
        assert_eq!(names(parts_to_explode(&document, &[])), ["Base", "Lid", "Left", "Knob"]);
        assert_eq!(names(parts_to_explode(&document, &[id(&document, "Knob")])), ["Cap", "Stem"]);
        let chosen = [id(&document, "Knob"), id(&document, "Cap"), id(&document, "Lid"), id(&document, "Key")];
        assert_eq!(names(parts_to_explode(&document, &chosen)), ["Knob", "Lid"]);
    }

    /// The largest part stays; the others go away from its middle, the one
    /// farthest out half the assembly's size, the rest in proportion. Along
    /// an axis they move only that way. Every move is in the part's own
    /// axes: the knob, turned a quarter and doubled, is told a quarter
    /// turned and half as far, so in the world it goes straight out.
    #[test]
    fn parts_move_away_from_the_largest_in_proportion() {
        let document = crate::demo::small_assembly();
        let parts = parts_to_explode(&document, &[]);
        let moves = plan_moves(&document, &parts, Direction::Outward, 0.5);
        assert!(moves.iter().all(|m| m.node != id(&document, "Base")), "the largest part moved");
        assert_eq!(moves.len(), 3);
        let placed = document.placements();
        let world = |name: &str| {
            let m = moves.iter().find(|m| m.node == id(&document, name)).unwrap();
            placed.world(m.node).matrix.transform_vector(m.offset)
        };
        let base = centre(&document, "Base");
        for name in ["Lid", "Left", "Knob"] {
            let out = (centre(&document, name) - base).normalize();
            let moved = world(name);
            assert!(moved.normalize().dot(out) > 0.9999, "{name} does not go straight out: {moved:?} against {out:?}");
        }
        let mut whole = tequila_core::math::Aabb::EMPTY;
        for &part in &parts {
            whole.extend(&document.tree.bounds(part, &|mesh| document.geometry.get(mesh).map(|m| m.bounds())));
        }
        let farthest = ["Lid", "Left", "Knob"].iter().map(|n| world(n).length()).fold(0.0f32, f32::max);
        assert!((farthest - 0.5 * whole.diagonal().length()).abs() < 1e-5, "{farthest}");

        let knob = moves.iter().find(|m| m.node == id(&document, "Knob")).unwrap();
        // Mostly out along world +X, which is the knob's own -Y; half as
        // long, for the knob is twice the size.
        assert!(knob.offset.y < 0.0 && knob.offset.y.abs() > 5.0 * knob.offset.x.abs(), "the knob's move in its own axes: {:?}", knob.offset);
        assert!((world("Knob").length() - 2.0 * knob.offset.length()).abs() < 1e-6);

        for m in plan_moves(&document, &parts, Direction::Y, 0.5) {
            let w = placed.world(m.node).matrix.transform_vector(m.offset);
            assert!(w.x.abs() < 1e-6 && w.z.abs() < 1e-6, "a move along Y went sideways: {w:?}");
        }
    }

    /// Parts whose middles are all in one place - washers on one axle -
    /// are spaced out evenly along the axis instead, in their order.
    #[test]
    fn parts_on_one_middle_are_spaced_out_evenly() {
        let document = crate::demo::small_assembly();
        let knob = id(&document, "Knob");
        let cap = id(&document, "Cap");
        // The base and the cap alone; then the cap's middle at the base's.
        let moves = plan_moves(&document, &[id(&document, "Base"), cap], Direction::Z, 1.0);
        assert_eq!(moves.len(), 1);
        let mut on_axle = document.clone();
        let world_cap = on_axle.tree.world_transform(cap);
        let to_base = centre(&on_axle, "Base") - world_cap.matrix.transform_point(Vec3::ZERO);
        let local = on_axle.tree.world_transform(knob).inverse.transform_vector(to_base);
        on_axle.tree.get_mut(cap).unwrap().transform = Transform::translation(local);
        let moves = plan_moves(&on_axle, &[id(&on_axle, "Base"), cap], Direction::Z, 1.0);
        let w = on_axle.placements().world(cap).matrix.transform_vector(moves[0].offset);
        assert!(w.z > 0.0 && w.x.abs() < 1e-6 && w.y.abs() < 1e-6, "{w:?}");
    }

    /// The lowest point of what is shown.
    fn lowest(document: &SceneDocument) -> f32 {
        crate::snapshot::visible_bounds(document).min.y
    }

    /// The assembly with its left part down on the floor, below the base's
    /// middle, so that taking it apart sends that part down.
    fn low_assembly() -> SceneDocument {
        let mut document = crate::demo::small_assembly();
        let left = id(&document, "Left");
        document.tree.get_mut(left).unwrap().transform = Transform::translation(tequila_core::math::vec3(-0.05, 0.015, 0.0));
        document
    }

    fn take_apart(document: &mut SceneDocument, selected: &[NodeId], direction: Direction, amount: f32) {
        let moves = plan_moves(document, &parts_to_explode(document, selected), direction, 0.5);
        let mut bus = CommandBus::new();
        bus.apply(document, Command::SetAnimation { animation: Some(Box::new(Animation::exploded(25, 24.0, moves, true))) }).unwrap();
        bus.apply(document, Command::ExplodeProduct { amount }).unwrap();
    }

    /// A part that would go through the floor lifts the whole product by
    /// just enough, all the way along, and the layout is the one without a
    /// floor; with none, the largest part stays. Under the floor the parts
    /// were missing from the render.
    #[test]
    fn a_product_taken_apart_stays_above_the_floor() {
        let start = low_assembly();
        for direction in [Direction::Outward, Direction::Y] {
            let mut floating = start.clone();
            floating.environment.ground.enabled = false;
            take_apart(&mut floating, &[], direction, 1.0);
            assert!(lowest(&floating) < -0.001, "nothing went below: the test tests nothing");
            assert_eq!(centre(&floating, "Base"), centre(&start, "Base"));

            let mut standing = start.clone();
            for amount in [0.1, 0.5, 0.9, 1.0] {
                take_apart(&mut standing, &[], direction, amount);
                assert!(lowest(&standing) > -1e-6, "{direction:?} at {amount}: {} below the floor", lowest(&standing));
                standing = start.clone();
            }
            take_apart(&mut standing, &[], direction, 1.0);
            assert!(lowest(&standing).abs() < 1e-6, "it rose further than it had to: {}", lowest(&standing));
            let up = centre(&standing, "Base") - centre(&floating, "Base");
            assert!(up.y > 0.001 && up.x.abs() < 1e-6 && up.z.abs() < 1e-6, "{up:?}");
            for name in ["Lid", "Left", "Knob", "Stem"] {
                assert!((centre(&standing, name) - centre(&floating, name) - up).length() < 1e-6, "{name} did not rise with the rest");
            }
            CommandBus::new().apply(&mut standing, Command::ExplodeProduct { amount: 0.0 }).unwrap();
            assert!(close(&transforms(&standing), &transforms(&start), 1e-6), "it did not go back down");
        }
        // Nothing goes down: nothing rises.
        let mut level = crate::demo::small_assembly();
        let base = centre(&level, "Base");
        take_apart(&mut level, &[], Direction::Y, 1.0);
        assert_eq!(centre(&level, "Base"), base);
    }

    /// Some of the parts taken apart: when they need room, the ones that
    /// were not chosen rise with them.
    #[test]
    fn the_rest_of_the_product_rises_with_the_chosen_parts() {
        let start = low_assembly();
        let mut document = start.clone();
        let chosen = [id(&start, "Base"), id(&start, "Left")];
        take_apart(&mut document, &chosen, Direction::Y, 1.0);
        let up = centre(&document, "Base") - centre(&start, "Base");
        assert!(up.y > 0.001, "{up:?}");
        for name in ["Lid", "Knob"] {
            assert!((centre(&document, name) - centre(&start, name) - up).length() < 1e-6, "{name} was left behind");
        }
        assert!(lowest(&document).abs() < 1e-6);
    }

    /// A hidden part - another variant, one an update dropped - decides
    /// nothing: the largest shown part stays, the hidden one goes where it
    /// belongs among the shown ones, and only a shown one lifts the product.
    #[test]
    fn a_hidden_part_does_not_decide_the_layout() {
        let mut start = crate::demo::small_assembly();
        let hide = |document: &mut SceneDocument, names: &[&str]| {
            let states = names.iter().map(|n| (id(document, n), false)).collect();
            CommandBus::new().apply(document, Command::SetVisibility { states }).unwrap();
        };
        hide(&mut start, &["Base"]);
        let mut floating = start.clone();
        floating.environment.ground.enabled = false;
        take_apart(&mut floating, &[], Direction::Y, 1.0);
        let went = |document: &SceneDocument, name: &str| centre(document, name) - centre(&start, name);
        assert_eq!(went(&floating, "Lid"), Vec3::ZERO, "the largest shown part stays");
        // The base stands level with the left part, so it goes as far down.
        assert!(went(&floating, "Left").y < -0.001);
        assert!((went(&floating, "Base") - went(&floating, "Left")).length() < 1e-6);

        // The base's underside is the lowest of all, but it is not shown.
        let mut standing = start.clone();
        take_apart(&mut standing, &[], Direction::Y, 1.0);
        assert!(went(&standing, "Lid").y > 0.001);
        assert!(lowest(&standing).abs() < 1e-6, "{}", lowest(&standing));

        // One shown part has nothing to come apart from.
        hide(&mut start, &["Left", "Knob"]);
        assert!(plan_moves(&start, &parts_to_explode(&start, &[]), Direction::X, 0.5).is_empty());
    }

    /// With nothing selected, a backdrop and a plane it stands on are no
    /// part of the product: the assembly comes apart, not away from them,
    /// and stays above the backdrop.
    #[test]
    fn a_backdrop_is_no_part_of_the_product() {
        use crate::shapes::{add, Shape};
        let mut document = low_assembly();
        document.environment.ground.enabled = false;
        let mut bus = CommandBus::new();
        let mut staging = Vec::new();
        for shape in [Shape::Backdrop, Shape::Plane] {
            let (payload, node) = add(&document, shape, None);
            bus.apply(&mut document, Command::Import { payload: Box::new(payload) }).unwrap();
            staging.push(node);
        }
        let names = |d: &SceneDocument| parts_to_explode(d, &[]).into_iter().map(|i| d.tree.get(i).unwrap().name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&document), ["Base", "Lid", "Left", "Knob"]);
        let before = staging.iter().map(|&n| document.tree.get(n).unwrap().transform).collect::<Vec<_>>();
        take_apart(&mut document, &[], Direction::Y, 1.0);
        let after = staging.iter().map(|&n| document.tree.get(n).unwrap().transform).collect::<Vec<_>>();
        assert_eq!(before, after, "the staging moved");
        let left = document.tree.bounds(id(&document, "Left"), &|mesh| document.geometry.get(mesh).map(|m| m.bounds()));
        assert!(left.min.y > -1e-6, "through the backdrop: {}", left.min.y);

        // A scene of added shapes and nothing else is the product.
        let mut shapes = SceneDocument::new();
        for shape in [Shape::Cube, Shape::Sphere, Shape::Backdrop] {
            let (payload, _) = add(&shapes, shape, None);
            bus.apply(&mut shapes, Command::Import { payload: Box::new(payload) }).unwrap();
        }
        assert_eq!(names(&shapes), ["Cube", "Sphere"]);
    }

    /// Amounts at frames: together at the first, apart at the last, eased;
    /// and apart at the middle and together again when it comes back.
    #[test]
    fn an_exploded_view_is_keyed_over_its_frames() {
        let apart = Animation::exploded(25, 24.0, Vec::new(), false);
        assert_eq!(apart.amount_at(0), Some(0.0));
        assert_eq!(apart.amount_at(24), Some(1.0));
        assert!((apart.amount_at(12).unwrap() - 0.5).abs() < 1e-6);
        assert!(apart.amount_at(1).unwrap() < 1.0 / 24.0, "not eased");
        assert_eq!(apart.yaw_at(3), None, "an exploded view turned the product");
        let back = Animation::exploded(25, 24.0, Vec::new(), true);
        assert_eq!((back.amount_at(0), back.amount_at(12), back.amount_at(24)), (Some(0.0), Some(1.0), Some(0.0)));
        assert_eq!(back.pose(12), vec![Command::ExplodeProduct { amount: 1.0 }]);
        let turntable = Animation::turntable(4, 24.0, 360.0);
        assert_eq!(turntable.pose(1), vec![Command::TurnProduct { yaw: std::f32::consts::FRAC_PI_2 }]);
    }

    /// Apart: each part where its move takes it, in the world, and the tree
    /// as it was - the same nodes under the same parents. Together again:
    /// every transform as it was. One undo puts it back exactly, and redo
    /// takes it apart again.
    #[test]
    fn exploding_and_reassembling_keep_the_parts_and_their_tree() {
        let mut document = exploding(Direction::Outward, false);
        let before = transforms(&document);
        let tree: Vec<(NodeId, Option<NodeId>, Vec<NodeId>)> = document.tree.iter().map(|n| (n.id, n.parent, n.children.clone())).collect();
        let lid = id(&document, "Lid");
        let world_move = {
            let m = document.animation.as_ref().unwrap().explode.as_ref().unwrap().moves.iter().find(|m| m.node == lid).copied().unwrap();
            document.placements().world(lid).matrix.transform_vector(m.offset)
        };
        let lid_before = centre(&document, "Lid");
        let mut bus = CommandBus::new();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 1.0 }).unwrap();
        let moved = centre(&document, "Lid") - lid_before;
        assert!((moved - world_move).length() < 1e-6, "{moved:?} against {world_move:?}");
        assert_eq!(document.exploded.amount, 1.0);
        let after: Vec<(NodeId, Option<NodeId>, Vec<NodeId>)> = document.tree.iter().map(|n| (n.id, n.parent, n.children.clone())).collect();
        assert_eq!(after, tree, "taking it apart changed the tree");
        assert_eq!(document.tree.get(id(&document, "Base")).unwrap().transform, before.iter().find(|(i, _)| *i == id(&document, "Base")).unwrap().1);
        let apart = transforms(&document);

        // Two clicks, as the Snapshots tab ends each.
        bus.end_interaction();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.0 }).unwrap();
        assert!(close(&transforms(&document), &before, 1e-7), "reassembled, the parts are not where they were");
        assert!(document.exploded.is_together());

        bus.undo(&mut document).unwrap();
        assert_eq!(transforms(&document), apart);
        bus.undo(&mut document).unwrap();
        assert_eq!(transforms(&document), before, "undo did not put it back exactly");
        assert_eq!(document.exploded, Exploded::default());
        bus.redo(&mut document).unwrap();
        assert_eq!(transforms(&document), apart);
    }

    /// A frame is a pose: shown after any other frame, or after the product
    /// was turned and taken apart in any order, it comes out where it
    /// comes out from the start - so the frames rendered from a queue and
    /// from the command line agree.
    #[test]
    fn a_frame_comes_out_the_same_whatever_came_before() {
        let mut document = exploding(Direction::Outward, true);
        if let Some(animation) = document.animation.as_mut() {
            animation.keys = vec![TurnKey { frame: 0, product_yaw: 0.0 }, TurnKey { frame: 25, product_yaw: 1.0 }];
        }
        let start = document.clone();
        let show = |document: &mut SceneDocument, frame: u32| {
            let pose = document.animation.as_ref().unwrap().pose(frame);
            let mut bus = CommandBus::new();
            for command in pose {
                bus.apply(document, command).unwrap();
            }
        };
        let mut fresh = start.clone();
        show(&mut fresh, 9);
        let mut again = start.clone();
        show(&mut again, 9);
        assert_eq!(transforms(&again), transforms(&fresh), "one frame twice from the start differs");
        let mut wandered = start.clone();
        for frame in [24, 3, 17, 12, 0, 20] {
            show(&mut wandered, frame);
        }
        show(&mut wandered, 9);
        assert!(close(&transforms(&wandered), &transforms(&fresh), 1e-6), "a frame depends on the ones shown before it");
        show(&mut wandered, 0);
        assert!(close(&transforms(&wandered), &transforms(&start), 1e-6), "frame 0 is not the assembly as it was");
    }

    /// The move turns with the product: taken apart, turned, put back
    /// together and turned back, every part is where it began.
    #[test]
    fn a_turned_product_goes_back_together() {
        let mut document = exploding(Direction::X, false);
        let before = transforms(&document);
        let mut bus = CommandBus::new();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 1.0 }).unwrap();
        bus.apply(&mut document, Command::TurnProduct { yaw: 1.2 }).unwrap();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.0 }).unwrap();
        bus.apply(&mut document, Command::TurnProduct { yaw: 0.0 }).unwrap();
        assert!(close(&transforms(&document), &before, 1e-6), "turning in between left the parts apart");
    }

    /// Replacing the exploded view while the product is apart, or taking it
    /// away, still puts each part back by the move it was shown with; a
    /// part moved by hand while apart keeps that move; and a part deleted
    /// while apart is no trouble.
    #[test]
    fn going_back_together_uses_the_moves_it_went_apart_by() {
        let mut document = exploding(Direction::Outward, false);
        let before = transforms(&document);
        let mut bus = CommandBus::new();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.7 }).unwrap();
        let wider = plan_moves(&document, &parts_to_explode(&document, &[]), Direction::Y, 2.0);
        bus.apply(&mut document, Command::SetAnimation { animation: Some(Box::new(Animation::exploded(10, 24.0, wider, false))) }).unwrap();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 1.0 }).unwrap();
        bus.apply(&mut document, Command::SetAnimation { animation: None }).unwrap();
        assert!(bus.apply(&mut document, Command::ExplodeProduct { amount: 0.5 }).is_err(), "apart with no exploded view");
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.0 }).unwrap();
        assert!(close(&transforms(&document), &before, 1e-6), "the replaced view's parts did not come back");

        let mut document = exploding(Direction::Outward, false);
        let lid = id(&document, "Lid");
        let lid_before = document.tree.get(lid).unwrap().transform;
        bus.apply(&mut document, Command::ExplodeProduct { amount: 1.0 }).unwrap();
        let nudged = Transform::from_matrix(tequila_core::math::Mat4::translation(Vec3::X * 0.01) * document.tree.get(lid).unwrap().transform.matrix).unwrap();
        bus.apply(&mut document, Command::SetTransform { transforms: vec![(lid, nudged)] }).unwrap();
        let left = id(&document, "Left");
        bus.apply(&mut document, Command::DeleteNodes { nodes: vec![left] }).unwrap();
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.0 }).unwrap();
        let back = document.tree.get(lid).unwrap().transform.matrix.transform_point(Vec3::ZERO);
        let expected = lid_before.matrix.transform_point(Vec3::ZERO) + Vec3::X * 0.01;
        assert!((back - expected).length() < 1e-6, "the hand's move was lost: {back:?} against {expected:?}");
    }

    /// A drag of the Apart slider is one undo step back to where it began;
    /// two drags are two.
    #[test]
    fn a_drag_apart_is_one_undo_step() {
        let mut document = exploding(Direction::Outward, false);
        let before = transforms(&document);
        let mut bus = CommandBus::new();
        for amount in [0.1, 0.4, 0.8] {
            bus.apply(&mut document, Command::ExplodeProduct { amount }).unwrap();
        }
        bus.end_interaction();
        let dragged = transforms(&document);
        bus.apply(&mut document, Command::ExplodeProduct { amount: 0.2 }).unwrap();
        bus.undo(&mut document).unwrap();
        assert_eq!(transforms(&document), dragged);
        bus.undo(&mut document).unwrap();
        assert_eq!(transforms(&document), before, "the drag took more than one undo");
        bus.redo(&mut document).unwrap();
        assert!(close(&transforms(&document), &dragged, 1e-7) && document.exploded.amount == 0.8);
    }

    /// Amounts that are not numbers, and views whose moves are not, are
    /// refused, and nothing changes.
    #[test]
    fn nonsense_is_refused() {
        let mut document = exploding(Direction::Outward, false);
        let before = document.clone();
        let mut bus = CommandBus::new();
        assert!(bus.apply(&mut document, Command::ExplodeProduct { amount: f32::NAN }).is_err());
        let mut broken = document.animation.clone().unwrap();
        broken.explode.as_mut().unwrap().moves[0].offset = Vec3::splat(f32::INFINITY);
        assert!(bus.apply(&mut document, Command::SetAnimation { animation: Some(Box::new(broken)) }).is_err());
        assert_eq!(document, before);
    }
}
