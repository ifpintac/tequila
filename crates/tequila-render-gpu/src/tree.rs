//! A tree the kernel walks itself, for cards that cannot trace rays in
//! hardware (`docs/07` R5.1): NVIDIA's GTX 10 and 16 series, AMD's cards
//! before the RX 6000, Intel's chips. Not a Mac's without ray queries
//! (`crate::device::NO_WALK_ON_A_MAC`).
//!
//! Each mesh has a tree of its triangles and the scene one of its instances,
//! as the hardware's structures are split, so a moved part is a new tree of
//! instances and no more. A node has up to eight children, their boxes in a
//! byte a side (Ylitie, Karras and Laine, "Efficient Incoherent Ray
//! Traversal on GPUs Through Compressed Wide BVHs", 2017): 80 bytes, read
//! whole, so a ray waits for memory a third as often as over a tree of
//! twos. `tree.wgsl` walks it; [`Forest::meet`] is the same walk here, for
//! the tests.

use bytemuck::{Pod, Zeroable};

/// How deep a walk may stand: what the kernel sets aside for the nodes it
/// has yet to visit (`tree.wgsl`'s TREE_STACK). A tree of instances and the
/// deepest mesh's together never take more ([`Tree::even`]).
pub const STACK: usize = 32;
/// The most triangles in a leaf, which the node's format can say.
const MOST_IN_A_LEAF: usize = 3;
/// What a ray pays for a node, and for a triangle, against each other.
const NODE_COST: f32 = 1.0;
const TRIANGLE_COST: f32 = 0.3;
/// The bins a split is looked for among.
const BINS: usize = 16;
/// Fewer primitives than this are split on the thread that has them.
const ALONE: usize = 4096;
/// Splits deeper than this are down the middle of what is left, so that no
/// shape makes a tree without end.
const DEEPEST_SPLIT: u32 = 48;

/// A node as the card reads it, five vec4s:
/// its corner, and the scale of its children's boxes along each axis with
/// which children are nodes in the last byte; its first child node and first
/// leaf primitive, then what each child is, a byte each; then the boxes'
/// low x, y and z and high x, y and z, eight bytes each.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable, PartialEq)]
pub struct Node {
    pub words: [[u32; 4]; 5],
}

/// A box, by its two corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Bounds {
    pub const NOTHING: Bounds = Bounds { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] };

    pub fn with(self, point: [f32; 3]) -> Bounds {
        self.and(Bounds { min: point, max: point })
    }

    pub fn and(self, other: Bounds) -> Bounds {
        let mut all = self;
        for a in 0..3 {
            all.min[a] = all.min[a].min(other.min[a]);
            all.max[a] = all.max[a].max(other.max[a]);
        }
        all
    }

    fn area(&self) -> f32 {
        let d = [0, 1, 2].map(|a| (self.max[a] - self.min[a]).max(0.0));
        d[0] * d[1] + d[1] * d[2] + d[2] * d[0]
    }

    fn middle(&self) -> [f32; 3] {
        [0, 1, 2].map(|a| 0.5 * self.min[a] + 0.5 * self.max[a])
    }

    /// Wider by a few of the last places its numbers have, so that a walk's
    /// own rounding never loses a triangle that touches its box's side.
    fn padded(&self) -> Bounds {
        let mut wider = *self;
        for a in 0..3 {
            let pad = self.min[a].abs().max(self.max[a].abs()) * 2.0f32.powi(-21) + f32::MIN_POSITIVE;
            wider.min[a] -= pad;
            wider.max[a] += pad;
        }
        wider
    }
}

/// A tree over some primitives.
#[derive(Clone, Debug)]
pub struct Tree {
    /// Its nodes, the root first. The first child node and first primitive
    /// of each count from the tree's own first.
    pub nodes: Vec<Node>,
    /// The primitives in the order its leaves name them.
    pub order: Vec<u32>,
    /// The nodes from the root to the deepest, both counted.
    pub depth: usize,
    /// What it is a tree over.
    pub bounds: Bounds,
}

/// A primitive while the tree is made.
#[derive(Clone, Copy)]
struct Item {
    bounds: Bounds,
    primitive: u32,
}

/// A node of the tree of twos made first: what is under it, and which items
/// those are. Its left child is the next node and its right one twice the
/// left one's items on, since `n` items make `2n - 1` nodes.
#[derive(Clone, Copy)]
struct Two {
    bounds: Bounds,
    first: u32,
    count: u32,
}

impl Tree {
    /// The tree over `boxes`, up to `leaf` of them in a leaf (three at the
    /// most). A box that is not finite is left out: nothing meets it.
    pub fn over(boxes: &[Bounds], leaf: usize) -> Tree {
        Tree::made(boxes, leaf, false)
    }

    /// The tree over `boxes` that is as shallow as they allow, each split
    /// down the middle of what it has: slower to walk, and for shapes that
    /// make the other deeper than [`STACK`] has room for.
    pub fn even(boxes: &[Bounds], leaf: usize) -> Tree {
        Tree::made(boxes, leaf, true)
    }

    fn made(boxes: &[Bounds], leaf: usize, even: bool) -> Tree {
        let leaf = leaf.clamp(1, MOST_IN_A_LEAF);
        let finite = |b: &Bounds| (0..3).all(|a| b.min[a].is_finite() && b.max[a].is_finite() && b.min[a] <= b.max[a]);
        let mut items: Vec<Item> =
            boxes.iter().enumerate().filter(|(_, b)| finite(b)).map(|(i, b)| Item { bounds: *b, primitive: i as u32 }).collect();
        if items.is_empty() {
            return Tree { nodes: vec![Node::default()], order: Vec::new(), depth: 1, bounds: Bounds::NOTHING };
        }
        let mut twos = vec![Two { bounds: Bounds::NOTHING, first: 0, count: 0 }; 2 * items.len() - 1];
        split(&mut items, &mut twos, 0, if even { DEEPEST_SPLIT } else { 0 });
        let choices = if even { Vec::new() } else { choices(&twos, leaf) };
        let mut tree = Tree { nodes: vec![Node::default()], order: Vec::with_capacity(items.len()), depth: 0, bounds: twos[0].bounds };
        // Each node still to be written: its place, the two it stands for
        // and how deep it is. The last found goes next, so that what a ray
        // reads one after the other lies together.
        let mut waiting = vec![(0usize, 0usize, 1usize)];
        while let Some((place, two, depth)) = waiting.pop() {
            tree.depth = tree.depth.max(depth);
            let mut children = Vec::with_capacity(8);
            if even {
                widest(&twos, two, leaf, &mut children);
            } else {
                chosen(&twos, &choices, two, &mut children);
            }
            let (node, below) = tree.written(&twos, &items, two, &children);
            tree.nodes[place] = node;
            waiting.extend(below.into_iter().map(|(place, two)| (place, two, depth + 1)));
        }
        tree
    }

    /// The node of the two at `two`, over `children` (each a two, and
    /// whether it is a leaf), its leaves' primitives put in the order and
    /// room made for its child nodes, which come back with their places.
    fn written(&mut self, twos: &[Two], items: &[Item], two: usize, children: &[(usize, bool)]) -> (Node, Vec<(usize, usize)>) {
        let boxes: Vec<Bounds> = children.iter().map(|&(c, _)| twos[c].bounds.padded()).collect();
        let all = boxes.iter().fold(Bounds::NOTHING, |all, b| all.and(*b));
        let (scale, exponents) = scales(&all);
        let slots = slots(&twos[two].bounds, &children.iter().map(|&(c, _)| twos[c].bounds).collect::<Vec<_>>());
        let mut kinds = [0u8; 8];
        let mut sides = [[0u8; 8]; 6];
        let mut nodes = 0u8;
        let (first_node, first_primitive) = (self.nodes.len(), self.order.len());
        let mut below = Vec::new();
        for (slot, child) in slots.into_iter().enumerate() {
            let Some(child) = child else { continue };
            let (at, is_leaf) = children[child];
            let bounds = &boxes[child];
            for a in 0..3 {
                sides[a][slot] = ((bounds.min[a] - all.min[a]) / scale[a]).floor().clamp(0.0, 255.0) as u8;
                sides[a + 3][slot] = ((bounds.max[a] - all.min[a]) / scale[a]).ceil().clamp(0.0, 255.0) as u8;
            }
            if is_leaf {
                let of = &twos[at];
                let offset = self.order.len() - first_primitive;
                // How many, as so many ones, over where its first bit goes.
                kinds[slot] = (((1u32 << of.count) - 1) << 5) as u8 | offset as u8;
                self.order.extend(items[of.first as usize..(of.first + of.count) as usize].iter().map(|i| i.primitive));
            } else {
                kinds[slot] = 0b0010_0000 | (24 + slot as u8);
                nodes |= 1 << slot;
                below.push((self.nodes.len(), at));
                self.nodes.push(Node::default());
            }
        }
        let word = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let side = |s: usize| [word(&sides[s][..4]), word(&sides[s][4..])];
        let pair = |a: [u32; 2], b: [u32; 2]| [a[0], a[1], b[0], b[1]];
        let node = Node {
            words: [
                [all.min[0].to_bits(), all.min[1].to_bits(), all.min[2].to_bits(), word(&[exponents[0], exponents[1], exponents[2], nodes])],
                [first_node as u32, first_primitive as u32, word(&kinds[..4]), word(&kinds[4..])],
                pair(side(0), side(1)),
                pair(side(2), side(3)),
                pair(side(4), side(5)),
            ],
        };
        (node, below)
    }
}

/// The steps a node's boxes are counted in along each axis, whole powers of
/// two, and their exponents as a float holds them: the least that reach
/// across it in 255.
fn scales(all: &Bounds) -> ([f32; 3], [u8; 3]) {
    let mut scale = [0.0; 3];
    let mut exponents = [0; 3];
    for a in 0..3 {
        let across = all.max[a] - all.min[a];
        // No finer than the corner's own last place, which the boxes are
        // counted from.
        let least = all.min[a].abs().max(all.max[a].abs()) * f32::EPSILON;
        let mut exponent = 1u32;
        let step = (across / 255.0).max(least);
        if step.is_normal() {
            exponent = (step.to_bits() >> 23).clamp(1, 253);
        }
        while exponent < 254 && (across / f32::from_bits(exponent << 23)).ceil() > 255.0 {
            exponent += 1;
        }
        exponents[a] = exponent as u8;
        scale[a] = f32::from_bits(exponent << 23);
    }
    (scale, exponents)
}

/// Which child goes in each of a node's eight places. A ray visits them from
/// the place its direction names, so each place takes the child that lies
/// furthest the other way: the first one met by the rays that ask it first.
fn slots(node: &Bounds, children: &[Bounds]) -> [Option<usize>; 8] {
    let middle = node.middle();
    let away = |child: &Bounds, slot: usize| -> f32 {
        let m = child.middle();
        (0..3).map(|a| (m[a] - middle[a]) * if slot >> (2 - a) & 1 == 1 { -1.0 } else { 1.0 }).sum()
    };
    let mut slots = [None; 8];
    let mut placed = [false; 8];
    for _ in 0..children.len() {
        let mut best: Option<(f32, usize, usize)> = None;
        for (c, child) in children.iter().enumerate().filter(|&(c, _)| !placed[c]) {
            for slot in (0..8).filter(|&s| slots[s].is_none()) {
                let cost = away(child, slot);
                if best.is_none_or(|(least, _, _)| cost < least) {
                    best = Some((cost, c, slot));
                }
            }
        }
        let (_, child, slot) = best.expect("a place for every child: there are eight, and no more children");
        slots[slot] = Some(child);
        placed[child] = true;
    }
    slots
}

/// The tree of twos over `items`, each split where a ray is likeliest to
/// miss one side (the surface-area heuristic, over [`BINS`] bins an axis).
fn split(items: &mut [Item], twos: &mut [Two], first: u32, depth: u32) {
    let bounds = items.iter().fold(Bounds::NOTHING, |all, i| all.and(i.bounds));
    twos[0] = Two { bounds, first, count: items.len() as u32 };
    if items.len() == 1 {
        return;
    }
    let left = best_split(items, depth);
    let (left_items, right_items) = items.split_at_mut(left);
    let (left_twos, right_twos) = twos[1..].split_at_mut(2 * left - 1);
    let right_first = first + left as u32;
    if left_items.len() + right_items.len() > ALONE {
        rayon::join(|| split(left_items, left_twos, first, depth + 1), || split(right_items, right_twos, right_first, depth + 1));
    } else {
        split(left_items, left_twos, first, depth + 1);
        split(right_items, right_twos, right_first, depth + 1);
    }
}

/// `items` put in two halves, and how many are in the first.
fn best_split(items: &mut [Item], depth: u32) -> usize {
    let middles = items.iter().fold(Bounds::NOTHING, |all, i| all.with(i.bounds.middle()));
    let across = [0, 1, 2].map(|a| middles.max[a] - middles.min[a]);
    let widest = (0..3).max_by(|&a, &b| across[a].total_cmp(&across[b])).expect("three axes");
    let half = items.len() / 2;
    if !(across[widest] > 0.0) {
        return half;
    }
    if depth < DEEPEST_SPLIT && items.len() > 2 {
        let bin = |item: &Item, a: usize| (((item.bounds.middle()[a] - middles.min[a]) / across[a] * BINS as f32) as usize).min(BINS - 1);
        let mut bins = [[(Bounds::NOTHING, 0usize); BINS]; 3];
        for item in items.iter() {
            for a in (0..3).filter(|&a| across[a] > 0.0) {
                let (bounds, count) = &mut bins[a][bin(item, a)];
                *bounds = bounds.and(item.bounds);
                *count += 1;
            }
        }
        let mut best: Option<(f32, usize, usize)> = None;
        for a in (0..3).filter(|&a| across[a] > 0.0) {
            let mut right = [0.0f32; BINS];
            let (mut all, mut count) = (Bounds::NOTHING, 0);
            for b in (1..BINS).rev() {
                all = all.and(bins[a][b].0);
                count += bins[a][b].1;
                right[b] = if count > 0 { all.area() * count as f32 } else { f32::INFINITY };
            }
            let (mut all, mut count) = (Bounds::NOTHING, 0);
            for b in 1..BINS {
                all = all.and(bins[a][b - 1].0);
                count += bins[a][b - 1].1;
                if count > 0 {
                    let cost = all.area() * count as f32 + right[b];
                    if cost.is_finite() && best.is_none_or(|(least, _, _)| cost < least) {
                        best = Some((cost, a, b));
                    }
                }
            }
        }
        if let Some((_, a, at)) = best {
            // The first `left` items those in the bins before `at`.
            let mut left = 0;
            for i in 0..items.len() {
                if bin(&items[i], a) < at {
                    items.swap(i, left);
                    left += 1;
                }
            }
            if left > 0 && left < items.len() {
                return left;
            }
        }
    }
    items.select_nth_unstable_by(half, |x, y| x.bounds.middle()[widest].total_cmp(&y.bounds.middle()[widest]));
    half
}

/// What to make of each two: where it is to be one child, whether that is a
/// leaf (`[0]`: 0) or a node (1); where it is to be `i` children, how many
/// its left side makes (`[i - 1]`, 0 for no more than `i - 1` would); and
/// where it is a node, how many of its eight are its left side's (`[7]`).
type Choice = [u8; 8];

/// The cheapest way to make a tree of eights of `twos`: the least a ray is
/// likely to pay under each two when it is one child, or two, up to seven,
/// from the bottom up (the paper's section 3.3).
fn choices(twos: &[Two], leaf: usize) -> Vec<Choice> {
    let mut choices = vec![[0u8; 8]; twos.len()];
    let mut costs = vec![[0.0f32; 7]; twos.len()];
    for n in (0..twos.len()).rev() {
        let two = &twos[n];
        let area = two.bounds.area();
        if two.count == 1 {
            costs[n] = [area * TRIANGLE_COST; 7];
            continue;
        }
        let left = n + 1;
        let right = n + 2 * twos[left].count as usize;
        // The least for `n` as `roots` children, and how many are the left's.
        let shared = |roots: usize| {
            (1..roots)
                .filter(|&k| k <= 7 && roots - k <= 7)
                .map(|k| (costs[left][k - 1] + costs[right][roots - k - 1], k as u8))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .expect("two roots at least")
        };
        let (under, of_eight) = shared(8);
        let as_node = under + area * NODE_COST;
        let as_leaf = if two.count as usize <= leaf { area * two.count as f32 * TRIANGLE_COST } else { f32::INFINITY };
        let mut cost = [0.0; 7];
        let mut choice = [0u8; 8];
        choice[7] = of_eight;
        choice[0] = (as_node < as_leaf) as u8;
        cost[0] = as_node.min(as_leaf);
        for i in 2..=7usize {
            let (split, k) = shared(i);
            if split < cost[i - 2] {
                cost[i - 1] = split;
                choice[i - 1] = k;
            } else {
                cost[i - 1] = cost[i - 2];
            }
        }
        costs[n] = cost;
        choices[n] = choice;
    }
    choices
}

/// The children of the node the two at `n` makes, as `choices` has it, each
/// with whether it is a leaf.
fn chosen(twos: &[Two], choices: &[Choice], n: usize, children: &mut Vec<(usize, bool)>) {
    fn gather(twos: &[Two], choices: &[Choice], n: usize, mut roots: usize, children: &mut Vec<(usize, bool)>) {
        if twos[n].count == 1 {
            return children.push((n, true));
        }
        while roots > 1 && choices[n][roots - 1] == 0 {
            roots -= 1;
        }
        if roots == 1 {
            return children.push((n, choices[n][0] == 0));
        }
        let left = choices[n][roots - 1] as usize;
        gather(twos, choices, n + 1, left, children);
        gather(twos, choices, n + 2 * twos[n + 1].count as usize, roots - left, children);
    }
    if twos[n].count == 1 {
        return children.push((n, true));
    }
    let left = choices[n][7] as usize;
    gather(twos, choices, n + 1, left, children);
    gather(twos, choices, n + 2 * twos[n + 1].count as usize, 8 - left, children);
}

/// The children of the node the two at `n` makes, the one with the most
/// under it opened until there are eight.
fn widest(twos: &[Two], n: usize, leaf: usize, children: &mut Vec<(usize, bool)>) {
    children.push((n, twos[n].count as usize <= leaf));
    while children.len() < 8 {
        let open = children.iter().enumerate().filter(|(_, (_, is_leaf))| !is_leaf).max_by_key(|(_, (c, _))| twos[*c].count).map(|(i, _)| i);
        let Some(open) = open else { break };
        let (c, _) = children.swap_remove(open);
        for child in [c + 1, c + 2 * twos[c + 1].count as usize] {
            children.push((child, twos[child].count as usize <= leaf));
        }
    }
}

/// A vec4 as the card holds it, which the trees' buffer is made of.
pub type Word = [u32; 4];
/// The vec4s of a node, and of a triangle: its three corners, the first with
/// the triangle's number in its mesh beside it.
pub const NODE_WORDS: usize = 5;
pub const TRIANGLE_WORDS: usize = 3;
/// What comes before the tree of instances: where its instances' records
/// start, and a nought the kernel's compiler cannot see is one.
const HEAD_WORDS: usize = 1;

/// A mesh's tree with its triangles: the nodes, then three vec4s a triangle
/// in the order the leaves name them.
#[derive(Clone, Debug)]
pub struct MeshTree {
    pub words: Vec<Word>,
    pub nodes: usize,
    pub depth: usize,
    pub bounds: Bounds,
}

impl MeshTree {
    /// The tree of the triangles `indices` name among `positions`. One with
    /// a corner that is not there or not finite is left out.
    pub fn of(positions: &[tequila_core::math::Vec3], indices: &[u32]) -> MeshTree {
        let corner = |i: u32| positions.get(i as usize).map_or([f32::NAN; 3], |p| [p.x, p.y, p.z]);
        let boxes: Vec<Bounds> = indices
            .chunks_exact(3)
            .map(|t| {
                let corners = [corner(t[0]), corner(t[1]), corner(t[2])];
                if corners.iter().flatten().any(|v| !v.is_finite()) {
                    return Bounds::NOTHING;
                }
                corners.iter().fold(Bounds::NOTHING, |all, c| all.with(*c))
            })
            .collect();
        let mut tree = Tree::over(&boxes, MOST_IN_A_LEAF);
        // Half the walk's room for the instances' tree over it.
        if tree.depth > STACK / 2 {
            tree = Tree::even(&boxes, MOST_IN_A_LEAF);
        }
        let mut words: Vec<Word> = Vec::with_capacity(tree.nodes.len() * NODE_WORDS + tree.order.len() * TRIANGLE_WORDS);
        words.extend(tree.nodes.iter().flat_map(|n| n.words));
        for &triangle in &tree.order {
            let at = 3 * triangle as usize;
            for (c, beside) in [triangle, 0, 0].into_iter().enumerate() {
                let p = corner(indices[at + c]);
                words.push([p[0].to_bits(), p[1].to_bits(), p[2].to_bits(), beside]);
            }
        }
        MeshTree { words, nodes: tree.nodes.len(), depth: tree.depth, bounds: tree.bounds }
    }
}

/// A mesh's tree in the buffer: its first vec4 counted from where the
/// meshes' trees start, how many of its nodes there are, how deep it is and
/// what it is over.
#[derive(Clone, Copy, Debug)]
pub struct Planted {
    pub first: usize,
    pub words: usize,
    pub nodes: usize,
    pub depth: usize,
    pub bounds: Bounds,
}

/// An instance to be met by rays, in its slot: its mesh's tree, the kinds of
/// ray that meet it, and its place (row-major 3 x 4).
#[derive(Clone, Copy, Debug)]
pub struct Standing {
    pub mesh: Planted,
    pub mask: u32,
    pub object_to_world: [[f32; 4]; 3],
}

/// The vec4s kept for a tree of `instances`, so that some more may be shown
/// without the meshes' trees being moved: a node and a record each, which is
/// more than any tree of them takes.
pub fn room_for(instances: usize) -> usize {
    HEAD_WORDS + instances.max(1).next_power_of_two().max(16) * (NODE_WORDS + 1)
}

/// About what a tree of so many triangles takes, in bytes, before it is made:
/// a node for every three or four of them, and each one's corners. More than
/// any has been seen to take (`a_tree_takes_about_what_it_is_said_to`).
pub fn about(triangles: usize) -> u64 {
    if triangles == 0 {
        return 0;
    }
    (triangles * TRIANGLE_WORDS * 16 + (triangles / 3 + 1) * NODE_WORDS * 16) as u64
}

/// The tree of `instances`, by slot, for a buffer whose meshes' trees start
/// at `meshes`: what goes in front of them.
pub fn over_instances(instances: &[Standing], meshes: usize) -> Vec<Word> {
    let boxes: Vec<Bounds> = instances.iter().map(placed).collect();
    let deepest = instances.iter().map(|i| i.mesh.depth).max().unwrap_or(0);
    let mut tree = Tree::over(&boxes, 1);
    // A level of the instances' tree may leave two entries behind it: the
    // nodes still to visit, and the instances.
    if tree.depth + 1 + deepest > STACK {
        tree = Tree::even(&boxes, 1);
    }
    debug_assert!(tree.depth + 1 + deepest <= STACK, "a walk {} and {deepest} deep", tree.depth);
    let records = HEAD_WORDS + tree.nodes.len() * NODE_WORDS;
    let mut words: Vec<Word> = Vec::with_capacity(records + tree.order.len());
    words.push([records as u32, 0, 0, 0]);
    words.extend(tree.nodes.iter().flat_map(|n| n.words));
    words.extend(tree.order.iter().map(|&slot| {
        let of = &instances[slot as usize];
        let first = meshes + of.mesh.first;
        [slot, of.mask, first as u32, (first + of.mesh.nodes * NODE_WORDS) as u32]
    }));
    words
}

/// Where an instance is: its mesh's bounds' corners put in their place, and
/// as much wider as the numbers they are made of are rounded.
fn placed(instance: &Standing) -> Bounds {
    let of = instance.mesh.bounds;
    if of.min[0] > of.max[0] {
        return Bounds::NOTHING;
    }
    let mut all = Bounds::NOTHING;
    let mut most = [0.0f32; 3];
    for corner in 0..8 {
        let c = [0, 1, 2].map(|a| if corner >> a & 1 == 0 { of.min[a] } else { of.max[a] });
        let m = &instance.object_to_world;
        all = all.with([0, 1, 2].map(|r| m[r][0] * c[0] + m[r][1] * c[1] + m[r][2] * c[2] + m[r][3]));
        for r in 0..3 {
            most[r] = most[r].max((m[r][0] * c[0]).abs() + (m[r][1] * c[1]).abs() + (m[r][2] * c[2]).abs() + m[r][3].abs());
        }
    }
    for a in 0..3 {
        let pad = most[a] * 2.0f32.powi(-21);
        all.min[a] -= pad;
        all.max[a] += pad;
    }
    all
}

/// What a walk met, and what it cost.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Met {
    /// The instance's slot, the triangle in its mesh, how far along the ray
    /// and where on the triangle (the second and third corners' shares).
    pub slot: u32,
    pub triangle: u32,
    pub t: f32,
    pub at: [f32; 2],
}

/// The nodes and triangles a walk looked at, and the most it set aside.
#[derive(Clone, Copy, Debug, Default)]
pub struct Walked {
    pub nodes: u32,
    pub triangles: u32,
    pub held: usize,
}

/// A ray as a walk uses it: its start, its way, one over each part of its
/// way, which of a node's eight places it asks first, and for its triangles
/// the axis it goes along the most and what slides the other two and that
/// one until it goes straight along it, a length at a time.
#[derive(Clone, Copy)]
struct Way {
    origin: [f32; 3],
    inverse: [f32; 3],
    octant: u32,
    axis: usize,
    slide: [f32; 3],
}

impl Way {
    fn new(origin: [f32; 3], direction: [f32; 3]) -> Way {
        let least = 2.0f32.powi(-64);
        let inverse = direction.map(|d| if d.abs() < least { 1.0 / least.copysign(d) } else { 1.0 / d });
        let octant = 7 - (0..3).map(|a| ((inverse[a] < 0.0) as u32) << (2 - a)).sum::<u32>();
        let d = direction.map(f32::abs);
        let axis = if d[2] >= d[0] && d[2] >= d[1] { 2 } else if d[0] >= d[1] { 0 } else { 1 };
        let turned = turned(direction, axis);
        let slide = [turned[0] / turned[2], turned[1] / turned[2], 1.0 / turned[2]];
        Way { origin, inverse, octant, axis, slide }
    }
}

/// A vector's parts in turn until its `axis` is the last.
fn turned(v: [f32; 3], axis: usize) -> [f32; 3] {
    [v[(axis + 1) % 3], v[(axis + 2) % 3], v[axis]]
}

/// `tree.wgsl`'s walk, step for step, over the trees in `words`: the nearest
/// triangle between `t_min` and `t_max` of the instances in `mask`, or where
/// `any` the first found. `inverses` are the instances' world to object, by
/// slot.
pub fn meet(words: &[Word], inverses: &[[[f32; 4]; 3]], origin: [f32; 3], direction: [f32; 3], t_min: f32, t_max: f32, mask: u32, any: bool) -> (Option<Met>, Walked) {
    const NODES: u32 = 0x00FF_FFFF;
    let mut walked = Walked::default();
    let mut met = None;
    let mut nearest = t_max;
    let world = Way::new(origin, direction);
    let (mut way, mut nodes_at, mut leaves_at) = (world, HEAD_WORDS as u32, words[0][0]);
    let mut stack: Vec<[u32; 2]> = Vec::new();
    let (mut inside, mut below, mut slot) = (false, 0, 0);
    let mut group = [0u32, 0x8000_0000];
    let mut leaves = [0u32; 2];
    loop {
        if group[1] > NODES {
            let bit = 31 - group[1].leading_zeros();
            group[1] &= !(1 << bit);
            if group[1] > NODES {
                stack.push(group);
            }
            let place = (bit - 24) ^ way.octant;
            let child = group[0] + (group[1] & !(u32::MAX << place)).count_ones();
            walked.nodes += 1;
            let at = (nodes_at + NODE_WORDS as u32 * child) as usize;
            let node: [Word; 5] = std::array::from_fn(|w| words[at + w]);
            let hits = children(&node, &way, t_min, nearest);
            group = [node[1][0], (hits & !NODES) | node[0][3] >> 24];
            leaves = [node[1][1], hits & NODES];
        } else {
            group = [0, 0];
        }
        while leaves[1] != 0 {
            let bit = leaves[1].trailing_zeros();
            leaves[1] &= leaves[1] - 1;
            if inside {
                walked.triangles += 1;
                let at = (leaves_at + TRIANGLE_WORDS as u32 * (leaves[0] + bit)) as usize;
                let corners = [0, 1, 2].map(|c| [0, 1, 2].map(|a| f32::from_bits(words[at + c][a])));
                if let Some((t, u, v)) = triangle(&way, &corners) {
                    if t > t_min && t < nearest {
                        nearest = t;
                        met = Some(Met { slot, triangle: words[at][3], t, at: [u, v] });
                        if any {
                            return (met, walked);
                        }
                    }
                }
            } else {
                let record = words[(leaves_at + leaves[0] + bit) as usize];
                if record[1] & mask == 0 {
                    continue;
                }
                if leaves[1] != 0 {
                    stack.push(leaves);
                }
                if group[1] > NODES {
                    stack.push(group);
                }
                walked.held = walked.held.max(stack.len());
                (inside, below, slot) = (true, stack.len(), record[0]);
                let m = &inverses[slot as usize];
                let point = [0, 1, 2].map(|r| m[r][0] * origin[0] + m[r][1] * origin[1] + m[r][2] * origin[2] + m[r][3]);
                let along = [0, 1, 2].map(|r| m[r][0] * direction[0] + m[r][1] * direction[1] + m[r][2] * direction[2]);
                way = Way::new(point, along);
                (nodes_at, leaves_at) = (record[2], record[3]);
                group = [0, 0x8000_0000];
                leaves = [0, 0];
            }
        }
        walked.held = walked.held.max(stack.len());
        if group[1] <= NODES {
            if inside && stack.len() == below {
                (inside, way, nodes_at, leaves_at) = (false, world, HEAD_WORDS as u32, words[0][0]);
            }
            let Some(next) = stack.pop() else { return (met, walked) };
            if next[1] > NODES {
                group = next;
            } else {
                leaves = next;
            }
        }
    }
}

/// Which of a node's children the ray meets: a bit each for the nodes, from
/// 24 by the place it asks them in, and for the leaves' primitives below.
fn children(node: &[Word; 5], way: &Way, t_min: f32, t_max: f32) -> u32 {
    let corner = [0, 1, 2].map(|a| f32::from_bits(node[0][a]));
    let step = [0, 1, 2].map(|a| f32::from_bits((node[0][3] >> (8 * a) & 0xFF) << 23) * way.inverse[a]);
    let start = [0, 1, 2].map(|a| (corner[a] - way.origin[a]) * way.inverse[a]);
    let byte = |words: [u32; 2], i: usize| (words[i / 4] >> (8 * (i % 4)) & 0xFF) as f32;
    let low = [[node[2][0], node[2][1]], [node[2][2], node[2][3]], [node[3][0], node[3][1]]];
    let high = [[node[3][2], node[3][3]], [node[4][0], node[4][1]], [node[4][2], node[4][3]]];
    let mut hits = 0;
    for i in 0..8 {
        let kind = node[1][2 + i / 4] >> (8 * (i % 4)) & 0xFF;
        let (mut near, mut far) = (t_min, t_max);
        for a in 0..3 {
            let (first, last) = if way.inverse[a] < 0.0 { (high[a], low[a]) } else { (low[a], high[a]) };
            near = near.max(byte(first, i) * step[a] + start[a]);
            far = far.min(byte(last, i) * step[a] + start[a]);
        }
        if near <= far * 1.000001 {
            let place = kind & 31;
            hits |= (kind >> 5) << if place >= 24 { place ^ way.octant } else { place };
        }
    }
    hits
}

/// Where a ray meets a triangle, and the shares of its second and third
/// corners. The corners are seen from the ray, going straight at the eye;
/// each edge's side is two products' difference, each product rounded on its
/// own, so its sign is never wrong, only nought, which counts as met from
/// both sides: no ray slips between two triangles that share an edge or a
/// corner (Woop, Benthin and Wald, "Watertight Ray/Triangle Intersection",
/// 2013).
fn triangle(way: &Way, corners: &[[f32; 3]; 3]) -> Option<(f32, f32, f32)> {
    let [a, b, c] = corners.map(|p| {
        let p = turned([p[0] - way.origin[0], p[1] - way.origin[1], p[2] - way.origin[2]], way.axis);
        [p[0] - way.slide[0] * p[2], p[1] - way.slide[1] * p[2], way.slide[2] * p[2]]
    });
    let u = c[0] * b[1] - c[1] * b[0];
    let v = a[0] * c[1] - a[1] * c[0];
    let w = b[0] * a[1] - b[1] * a[0];
    if u.min(v).min(w) < 0.0 && u.max(v).max(w) > 0.0 {
        return None;
    }
    let all = u + v + w;
    if all == 0.0 {
        return None;
    }
    Some(((u * a[2] + v * b[2] + w * c[2]) / all, v / all, w / all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_core::math::{vec3, Vec3};

    /// Numbers from nought to one, the same each time.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        fn point(&mut self, size: f32) -> Vec3 {
            vec3(self.roll() - 0.5, self.roll() - 0.5, self.roll() - 0.5) * size
        }
        fn way(&mut self) -> [f32; 3] {
            loop {
                let v = self.point(2.0);
                let length = v.dot(v);
                if length > 1e-3 && length < 1.0 {
                    return [v.x, v.y, v.z];
                }
            }
        }
    }

    const HERE: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

    /// The buffer of a scene of `meshes`, each instance a mesh, a mask and
    /// how far along x it stands; and the instances' inverses.
    fn scene(meshes: &[MeshTree], instances: &[(usize, u32, f32)]) -> (Vec<Word>, Vec<[[f32; 4]; 3]>) {
        let mut first = 0;
        let planted: Vec<Planted> = meshes
            .iter()
            .map(|m| {
                let there = Planted { first, words: m.words.len(), nodes: m.nodes, depth: m.depth, bounds: m.bounds };
                first += m.words.len();
                there
            })
            .collect();
        let moved = |x: f32| [[1.0, 0.0, 0.0, x], HERE[1], HERE[2]];
        let standing: Vec<Standing> = instances.iter().map(|&(m, mask, x)| Standing { mesh: planted[m], mask, object_to_world: moved(x) }).collect();
        let room = room_for(instances.len());
        let mut words = over_instances(&standing, room);
        assert!(words.len() <= room, "{} vec4s of instances' tree in room for {room}", words.len());
        words.resize(room, [0; 4]);
        words.extend(meshes.iter().flat_map(|m| m.words.iter().copied()));
        (words, instances.iter().map(|&(_, _, x)| moved(-x)).collect())
    }

    /// The nearest triangle by asking every one of them.
    fn nearest(positions: &[Vec3], indices: &[u32], origin: [f32; 3], direction: [f32; 3], t_min: f32, t_max: f32) -> Option<f32> {
        let way = Way::new(origin, direction);
        indices
            .chunks_exact(3)
            .filter_map(|t| triangle(&way, &[0, 1, 2].map(|c| positions[t[c] as usize]).map(|p| [p.x, p.y, p.z])))
            .map(|(t, _, _)| t)
            .filter(|&t| t > t_min && t < t_max)
            .min_by(f32::total_cmp)
    }

    fn soup(dice: &mut Dice, triangles: usize, size: f32) -> (Vec<Vec3>, Vec<u32>) {
        let positions = (0..triangles)
            .flat_map(|_| {
                let at = dice.point(10.0);
                [at + dice.point(size), at + dice.point(size), at + dice.point(size)]
            })
            .collect();
        (positions, (0..3 * triangles as u32).collect())
    }

    /// A ball of `n` by `2n` faces.
    fn ball(n: usize) -> (Vec<Vec3>, Vec<u32>) {
        let mut positions = Vec::new();
        for i in 0..=n {
            for j in 0..2 * n {
                let (a, b) = (std::f32::consts::PI * i as f32 / n as f32, std::f32::consts::PI * j as f32 / n as f32);
                positions.push(vec3(a.sin() * b.cos(), a.sin() * b.sin(), a.cos()));
            }
        }
        let at = |i: usize, j: usize| (i * 2 * n + j % (2 * n)) as u32;
        let indices = (0..n).flat_map(|i| (0..2 * n).flat_map(move |j| [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j), at(i + 1, j + 1), at(i, j + 1)])).collect();
        (positions, indices)
    }

    /// Every ray finds in the tree what asking every triangle finds: over
    /// triangles large and small, ways along the axes, and trees of one.
    #[test]
    fn a_walk_finds_the_nearest_triangle() {
        let mut dice = Dice(7);
        for (triangles, size) in [(1, 4.0), (2, 4.0), (4, 3.0), (40, 3.0), (3000, 0.5), (3000, 4.0)] {
            let (positions, indices) = soup(&mut dice, triangles, size);
            let tree = MeshTree::of(&positions, &indices);
            let (words, inverses) = scene(&[tree], &[(0, 1, 0.0)]);
            let mut found = 0;
            for ray in 0..2000 {
                let origin = dice.point(14.0);
                let origin = [origin.x, origin.y, origin.z];
                let direction = match ray % 8 {
                    0 => [0.0, 0.0, -1.0],
                    1 => [1.0, 0.0, 0.0],
                    2 => [0.0, -1.0, 1.0],
                    _ => dice.way(),
                };
                let (t_min, t_max) = if ray % 3 == 0 { (1.0, 8.0) } else { (0.0, f32::INFINITY) };
                let every = nearest(&positions, &indices, origin, direction, t_min, t_max);
                let (met, walked) = meet(&words, &inverses, origin, direction, t_min, t_max, 1, false);
                assert_eq!(met.map(|m| m.t), every, "{triangles} triangles of {size}, ray {ray} from {origin:?} along {direction:?}");
                assert!(walked.held <= STACK);
                let (any, _) = meet(&words, &inverses, origin, direction, t_min, t_max, 1, true);
                assert_eq!(any.is_some(), every.is_some(), "any of {triangles} triangles, ray {ray}");
                found += every.is_some() as usize;
            }
            assert!(found > 0, "{triangles} triangles of {size}: no ray met any");
        }
    }

    /// No ray from inside a closed ball gets out between its triangles, aimed
    /// at their corners and edges too, however far from nought the ball is.
    #[test]
    fn no_ray_slips_between_two_triangles() {
        let mut dice = Dice(11);
        let (round, indices) = ball(24);
        for away in [0.0, 1000.0] {
            let positions: Vec<Vec3> = round.iter().map(|p| *p + vec3(away, -away, away)).collect();
            let (words, inverses) = scene(&[MeshTree::of(&positions, &indices)], &[(0, 1, 0.0)]);
            for ray in 0..20_000 {
                let from = dice.point(0.8) + vec3(away, -away, away);
                let triangle = 3 * ((dice.roll() * (indices.len() / 3) as f32) as usize).min(indices.len() / 3 - 1);
                let [a, b] = [0, 1].map(|c| positions[indices[triangle + c] as usize]);
                let to = if ray % 2 == 0 { a } else { a + (b - a) * dice.roll() };
                let way = to - from;
                let (met, _) = meet(&words, &inverses, [from.x, from.y, from.z], [way.x, way.y, way.z], 0.0, f32::INFINITY, 1, false);
                assert!(met.is_some(), "ray {ray} from {from:?} to {to:?} got out");
            }
        }
    }

    /// A ray meets the instance in front, in its own place, of those that
    /// answer its mask; and a scene of nothing, or of a mesh of triangles
    /// that are not there, is met by none.
    #[test]
    fn a_walk_meets_the_instances_its_mask_asks_for() {
        let (positions, indices) = ball(8);
        let ball = MeshTree::of(&positions, &indices);
        let instances: Vec<(usize, u32, f32)> = (0..300).map(|i| (0, if i % 3 == 0 { 1 } else { 3 }, 4.0 * i as f32)).collect();
        let (words, inverses) = scene(&[ball.clone()], &instances);
        let ask = |x: f32, mask: u32| meet(&words, &inverses, [x, 0.01, 0.02], [1.0, 0.0, 0.0], 0.0, f32::INFINITY, mask, false).0;
        for i in 0..299 {
            let met = ask(4.0 * i as f32 - 2.0, 1).expect("a ball ahead");
            assert_eq!(met.slot, i);
            assert!((met.t - 1.0).abs() < 0.05, "at {}", met.t);
            let met = ask(4.0 * i as f32 - 2.0, 2).expect("one in the mask ahead");
            assert_eq!(met.slot, if i % 3 == 0 { i + 1 } else { i });
        }
        assert_eq!(ask(0.0, 4), None, "none is in that mask");
        let (words, inverses) = scene(&[], &[]);
        assert_eq!(meet(&words, &inverses, [0.0; 3], [1.0, 0.0, 0.0], 0.0, 10.0, 1, false).0, None);
        let missing = MeshTree::of(&[vec3(f32::NAN, 0.0, 0.0), vec3(1.0, 0.0, 0.0)], &[0, 1, 1, 1, 1, 9]);
        let (words, inverses) = scene(&[missing], &[(0, 1, 0.0)]);
        assert_eq!(meet(&words, &inverses, [-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 10.0, 1, false).0, None);
    }

    /// Shapes that would make a tree without end, or a deep one, are walked
    /// in the room there is: all triangles in one place, each twice as far
    /// as the last, and the even tree itself.
    #[test]
    fn a_tree_is_never_deeper_than_a_walk_may_stand() {
        let one = [vec3(0.0, 0.0, 0.0), vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)];
        let heap: Vec<Vec3> = (0..5000).flat_map(|_| one).collect();
        let far: Vec<Vec3> = (0..200).flat_map(|i| one.map(|p| (p + vec3(1.0, 1.0, 0.0)) * 1.5f32.powi(i - 100))).collect();
        for (name, positions) in [("a heap", heap), ("ever further", far)] {
            let indices: Vec<u32> = (0..positions.len() as u32).collect();
            let tree = MeshTree::of(&positions, &indices);
            assert!(tree.depth <= STACK / 2, "{name}: {} deep", tree.depth);
            let (words, inverses) = scene(&[tree], &[(0, 1, 0.0)]);
            for t in positions.chunks_exact(3).step_by(37) {
                let at = (t[0] + t[1] + t[2]) / 3.0;
                let (met, walked) = meet(&words, &inverses, [at.x, at.y, 1.0], [0.0, 0.0, -1.0], 0.0, 2.0, 1, false);
                assert_eq!(met.map(|m| m.t), Some(1.0), "{name}, at {at:?}");
                assert!(walked.held <= STACK);
            }
        }
        let mut dice = Dice(3);
        let boxes: Vec<Bounds> = (0..20_000).map(|_| dice.point(10.0)).map(|p| Bounds::NOTHING.with([p.x, p.y, p.z])).collect();
        let even = Tree::even(&boxes, 3);
        assert!(even.depth <= 7, "20,000 boxes made evenly: {} deep", even.depth);
        let mut named = even.order.clone();
        named.sort_unstable();
        assert_eq!(named, (0..20_000).collect::<Vec<u32>>(), "each box in one leaf");
    }

    /// What is set aside for a tree before it is made holds it, and is not
    /// half as much again.
    #[test]
    fn a_tree_takes_about_what_it_is_said_to() {
        let mut dice = Dice(5);
        let shapes = [("a ball", ball(60)), ("a soup", soup(&mut dice, 20_000, 0.3))];
        for (name, (positions, indices)) in shapes {
            let takes = MeshTree::of(&positions, &indices).words.len() as f64 * 16.0;
            let said = about(indices.len() / 3) as f64;
            eprintln!("{name}: {:.1} bytes a triangle, {:.1} said", takes / (indices.len() / 3) as f64, said / (indices.len() / 3) as f64);
            assert!(takes <= said && said < 1.5 * takes, "{name}: {takes} bytes, {said} said");
        }
    }
}
