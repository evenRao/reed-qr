use std::{cmp::Reverse, collections::BinaryHeap};

use rxing::{
    Point,
    common::{BitMatrix, Quadrilateral, cpp_essentials::FindConcentricPatternCorners},
    point,
};

// Distances and errors are in modules unless noted otherwise.
/// Approximate distance between nodes.
const SPACING: f32 = 3.0;
/// A smaller correction does not need a second fit.
const SETTLED: f32 = 0.03;
/// Average error of a node that needs no further attempts.
const GOOD_COST: f32 = 0.1;
/// Edges farther from a boundary than this do not pull on the fit.
const MAX_RESIDUAL: f32 = 0.36;
const SCANS_PER_MODULE: f32 = 4.0;
const BUCKET: f32 = 2.0;
/// Edges per pixel. Noise has more than any symbol that could be followed.
const MAX_EDGE_DENSITY: f32 = 0.45;
const WORD: usize = usize::BITS as usize;
const MAX_DIMENSION: usize = 177;

/// A grayscale image in packed rows.
#[derive(Clone, Copy)]
pub(crate) struct Gray<'a> {
    pub(crate) pixels: &'a [u8],
    pub(crate) width: usize,
    pub(crate) height: usize,
}

/// How closely nodes follow the image.
#[derive(Clone, Copy)]
pub(crate) struct Stiffness {
    /// Radius of the neighborhood that a node is fitted to, in modules.
    reach: f32,
    /// Pull towards the prediction, in units of one edge pixel.
    prior: f32,
}

/// For clear edges on a surface that may be strongly bent.
pub(crate) const FLEXIBLE: Stiffness = Stiffness {
    reach: 3.6,
    prior: 4.0,
};
/// For the uncertain edges of a sharpened image.
pub(crate) const STIFF: Stiffness = Stiffness {
    reach: 4.4,
    prior: 12.0,
};

/// The affine map around a point: `position + across * du + down * dv`.
#[derive(Clone, Copy)]
struct Frame {
    position: Point,
    across: Point,
    down: Point,
}

impl Frame {
    /// Rows of the inverse map, from pixels to modules.
    fn inverse(&self) -> Option<(Point, Point)> {
        let determinant = self.across.x * self.down.y - self.across.y * self.down.x;
        (determinant.abs() > 1.0).then(|| {
            (
                point(self.down.y, -self.down.x) / determinant,
                point(-self.across.y, self.across.x) / determinant,
            )
        })
    }
}

#[derive(Clone, Copy)]
struct Edge {
    position: Point,
    gradient: Point,
}

/// The boundaries between dark and light in the region of a symbol.
struct Edges {
    buckets: Vec<Vec<Edge>>,
    left: f32,
    top: f32,
    size: f32,
    columns: usize,
    rows: usize,
}

/// The pixel position of every module center.
pub(crate) struct Grid {
    pub(crate) dimension: usize,
    positions: Vec<Point>,
}

impl Grid {
    pub(crate) fn at(&self, column: usize, row: usize) -> Point {
        self.positions[row * self.dimension + column]
    }
}

/// A symbol whose module grid can be followed outwards from its finder patterns,
/// even if the surface is bent.
pub(crate) struct Symbol {
    edges: Edges,
    module: f32,
    stiffness: Stiffness,
    /// Bottom left, top left and top right.
    frames: [Frame; 3],
    /// Possible numbers of modules per side, most likely first.
    pub(crate) dimensions: Vec<usize>,
}

impl Symbol {
    pub(crate) fn new(
        gray: Gray,
        image: &BitMatrix,
        finders: [(Point, i32); 3],
        stiffness: Stiffness,
    ) -> Option<Self> {
        let [bottom_left, top_left, top_right] = finders;
        let module = finders.iter().map(|f| f.1 as f32).sum::<f32>() / 21.0;
        let (right, down) = (top_right.0 - top_left.0, bottom_left.0 - top_left.0);
        let across = right * (module / right.length());
        let down = down * (module / down.length());
        let edges = Edges::new(gray, image, finders.map(|f| f.0), module)?;
        let frames = finders.map(|finder| finder_frame(image, finder, across, down));

        let tracker = Tracker::new(&edges, MAX_DIMENSION, module, stiffness);
        let start = tracker.fit(3.5, 3.5, frames[1]).0;
        let mut sizes: Vec<(f32, usize)> = [(false, top_right.0), (true, bottom_left.0)]
            .into_iter()
            .filter_map(|(vertical, target)| tracker.walk(start, vertical, target))
            .map(|distance| {
                // Sizes are 21, 25, … 177.
                let version = ((distance - 10.0) / 4.0).round().clamp(1.0, 40.0);
                (
                    (distance - 10.0 - 4.0 * version).abs(),
                    version as usize * 4 + 17,
                )
            })
            .collect();
        sizes.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut dimensions: Vec<_> = sizes.into_iter().map(|(_, size)| size).collect();
        dimensions.dedup();
        Some(Self {
            edges,
            module,
            stiffness,
            frames,
            dimensions,
        })
    }

    /// Locates every module, given the size of the symbol.
    pub(crate) fn grid(&self, dimension: usize) -> Grid {
        let far = dimension as f32 - 3.5;
        let mut tracker = Tracker::new(&self.edges, dimension, self.module, self.stiffness);
        for ((u, v), frame) in [(3.5, far), (3.5, 3.5), (far, 3.5)]
            .into_iter()
            .zip(self.frames)
        {
            tracker.seed(u, v, frame);
        }
        tracker.grow();
        Grid {
            dimension,
            positions: tracker.positions(),
        }
    }
}

/// Estimates the axes at a finder pattern from the corners of its dark ring.
fn finder_frame(image: &BitMatrix, finder: (Point, i32), across: Point, down: Point) -> Frame {
    let rough = Frame {
        position: finder.0,
        across,
        down,
    };
    let Some(Quadrilateral(corners)) = FindConcentricPatternCorners(image, finder.0, finder.1, 2)
    else {
        return rough;
    };
    let mut frame = Frame {
        position: point(0.0, 0.0),
        across: point(0.0, 0.0),
        down: point(0.0, 0.0),
    };
    let mut seen = [false; 4];
    for corner in corners {
        let Some((u, v)) = rough.inverse() else {
            return rough;
        };
        let offset = corner - finder.0;
        let (right, below) = (u.dot(offset) > 0.0, v.dot(offset) > 0.0);
        seen[usize::from(right) + 2 * usize::from(below)] = true;
        frame.position += corner / 4.0;
        // The corners are three modules from the center on both axes.
        frame.across += corner * (if right { 1.0 } else { -1.0 } / 12.0);
        frame.down += corner * (if below { 1.0 } else { -1.0 } / 12.0);
    }
    if seen == [true; 4] { frame } else { rough }
}

impl Edges {
    fn new(gray: Gray, image: &BitMatrix, finders: [Point; 3], module: f32) -> Option<Self> {
        let [bottom_left, top_left, top_right] = finders;
        let corners = [
            top_left,
            top_right,
            bottom_left,
            top_right + bottom_left - top_left,
        ];
        let margin = 7.0 * module;
        let bound =
            |value: f32, limit: usize| (value.max(1.0) as usize).min(limit.saturating_sub(2));
        let min =
            |f: fn(&Point) -> f32| corners.iter().map(f).fold(f32::INFINITY, f32::min) - margin;
        let max = |f: fn(&Point) -> f32| corners.iter().map(f).fold(0.0, f32::max) + margin;
        let (left, right) = (
            bound(min(|p| p.x), gray.width),
            bound(max(|p| p.x), gray.width),
        );
        let (top, bottom) = (
            bound(min(|p| p.y), gray.height),
            bound(max(|p| p.y), gray.height),
        );
        if left >= right || top >= bottom {
            return None;
        }
        let size = (module * BUCKET).max(3.0);
        let columns = ((right - left) as f32 / size) as usize + 1;
        let rows = ((bottom - top) as f32 / size) as usize + 1;
        let mut edges = Self {
            buckets: vec![Vec::new(); columns * rows],
            left: left as f32,
            top: top as f32,
            size,
            columns,
            rows,
        };
        // Large modules have more edge pixels than the fit needs.
        let stride = ((module / SCANS_PER_MODULE).round() as usize).max(1);
        let limit = MAX_EDGE_DENSITY * (right - left) as f32 / stride as f32;
        let mut count = 0;
        let mut below = image.getRow(top as u32);
        for y in top..bottom {
            let row = below;
            below = image.getRow(y as u32 + 1);
            let (words, next) = (row.getBitArray(), below.getBitArray());
            for index in left / WORD..=(right - 1) / WORD {
                let word = words[index];
                let following = words.get(index + 1).copied().unwrap_or(word >> (WORD - 1));
                let right_changes = word ^ ((word >> 1) | (following << (WORD - 1)));
                let down_changes = word ^ next[index];
                for (mut changes, dx, dy) in [(right_changes, 1, 0), (down_changes, 0, 1)] {
                    while changes != 0 {
                        let x = index * WORD + changes.trailing_zeros() as usize;
                        let line = if dx == 1 { y } else { x };
                        if (left..right).contains(&x) && line.is_multiple_of(stride) {
                            edges.add(gray, x, y, dx, dy);
                            count += 1;
                        }
                        changes &= changes - 1;
                    }
                }
            }
            if count as f32 > limit * (y - top + 16) as f32 {
                return None;
            }
        }
        Some(edges)
    }

    /// Adds the edge between a pixel and its right or lower neighbor.
    fn add(&mut self, gray: Gray, x: usize, y: usize, dx: usize, dy: usize) {
        let at = |x: usize, y: usize| f32::from(gray.pixels[y * gray.width + x]);
        let slope =
            |x: usize, y: usize| point(at(x + 1, y) - at(x - 1, y), at(x, y + 1) - at(x, y - 1));
        let (nx, ny) = ((x + dx).min(gray.width - 2), (y + dy).min(gray.height - 2));
        let gradient = slope(x, y) + slope(nx, ny);
        let length = gradient.length();
        if length < 1.0 {
            return;
        }
        let position = point(
            x as f32 + 0.5 + dx as f32 / 2.0,
            y as f32 + 0.5 + dy as f32 / 2.0,
        );
        let bucket = self.bucket(position.x, position.y);
        self.buckets[bucket.1 * self.columns + bucket.0].push(Edge {
            position,
            gradient: gradient / length,
        });
    }

    fn bucket(&self, x: f32, y: f32) -> (usize, usize) {
        (
            (((x - self.left) / self.size).max(0.0) as usize).min(self.columns - 1),
            (((y - self.top) / self.size).max(0.0) as usize).min(self.rows - 1),
        )
    }

    fn near(&self, center: Point, radius: f32) -> impl Iterator<Item = &Edge> {
        let (left, top) = self.bucket(center.x - radius, center.y - radius);
        let (right, bottom) = self.bucket(center.x + radius, center.y + radius);
        (top..=bottom)
            .flat_map(move |row| (left..=right).map(move |column| row * self.columns + column))
            .flat_map(|index| &self.buckets[index])
    }
}

#[derive(Clone, Copy)]
struct Node {
    frame: Frame,
    /// Lower is more reliable.
    cost: f32,
    done: bool,
}

struct Tracker<'a> {
    edges: &'a Edges,
    dimension: usize,
    module: f32,
    stiffness: Stiffness,
    /// Nodes per side.
    side: usize,
    /// Modules between nodes.
    spacing: f32,
    nodes: Vec<Option<Node>>,
}

impl<'a> Tracker<'a> {
    fn new(edges: &'a Edges, dimension: usize, module: f32, stiffness: Stiffness) -> Self {
        let span = (dimension - 1) as f32;
        let cells = (span / SPACING).round();
        let side = cells as usize + 1;
        Self {
            edges,
            dimension,
            module,
            stiffness,
            side,
            spacing: span / cells,
            nodes: vec![None; side * side],
        }
    }

    /// Follows the grid from one finder pattern to another and returns the number of
    /// modules between their centers.
    fn walk(&self, start: Frame, vertical: bool, target: Point) -> Option<f32> {
        let mut frame = start;
        let (mut u, mut v) = (3.5, 3.5);
        for _ in 0..MAX_DIMENSION / 2 {
            let (to_u, to_v) = frame.inverse()?;
            let rest = target - frame.position;
            let (mut along, mut aside) = (to_u.dot(rest), to_v.dot(rest));
            if vertical {
                (along, aside) = (aside, along);
            }
            if along <= 1.0 {
                return (along > -2.0 && aside.abs() < 1.5)
                    .then_some(if vertical { v } else { u } + along - 3.5);
            }
            let step = along.min(2.0).round().max(1.0);
            let next = if vertical { frame.down } else { frame.across };
            if vertical {
                v += step
            } else {
                u += step
            }
            frame.position += next * step;
            frame = self.fit(u, v, frame).0;
        }
        None
    }

    fn coordinate(&self, index: usize) -> f32 {
        index as f32 * self.spacing + 0.5
    }

    fn seed(&mut self, u: f32, v: f32, frame: Frame) {
        let (frame, _) = self.fit(u, v, frame);
        for row in 0..self.side {
            for column in 0..self.side {
                let (right, down) = (self.coordinate(column) - u, self.coordinate(row) - v);
                if right.abs().max(down.abs()) <= 0.6 * self.spacing {
                    let start = Frame {
                        position: frame.position + frame.across * right + frame.down * down,
                        ..frame
                    };
                    self.place(row * self.side + column, start);
                }
            }
        }
    }

    /// Fits a node to the image and keeps the result if it is the best so far.
    fn place(&mut self, index: usize, start: Frame) {
        let (u, v) = (
            self.coordinate(index % self.side),
            self.coordinate(index / self.side),
        );
        let (frame, cost) = self.fit(u, v, start);
        if self.nodes[index].is_none_or(|node| cost < node.cost) {
            self.nodes[index] = Some(Node {
                frame,
                cost,
                done: false,
            });
        }
    }

    /// Reaches the remaining nodes from those next to them.
    fn grow(&mut self) {
        // Most reliable nodes first. Costs are below 2, so this keeps their order.
        let rank = |cost: f32| Reverse((cost * 65536.0) as u32);
        let open = |(index, node): (usize, &Option<Node>)| node.map(|n| (rank(n.cost), index));
        let mut queue: BinaryHeap<_> = self.nodes.iter().enumerate().filter_map(open).collect();
        while let Some((_, index)) = queue.pop() {
            // A node is queued again whenever its fit improves.
            let Some(node) = self.nodes[index].as_mut().filter(|node| !node.done) else {
                continue;
            };
            node.done = true;
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let Some(open) = self.neighbor(index, dx, dy) else {
                    continue;
                };
                // A good fit from one side does not improve much from another.
                if self.nodes[open].is_none_or(|node| !node.done && node.cost > GOOD_COST) {
                    if let Some(start) = self.predict(open) {
                        self.place(open, start);
                    }
                    queue.extend(self.nodes[open].map(|node| (rank(node.cost), open)));
                }
            }
        }
    }

    fn neighbor(&self, index: usize, dx: isize, dy: isize) -> Option<usize> {
        let column = (index % self.side).checked_add_signed(dx)?;
        let row = (index / self.side).checked_add_signed(dy)?;
        (column < self.side && row < self.side).then_some(row * self.side + column)
    }

    /// Extends the grid from the finished nodes around a node, following its curvature
    /// where two of them are in line.
    fn predict(&self, index: usize) -> Option<Frame> {
        let zero = point(0.0, 0.0);
        let mut sum = Frame {
            position: zero,
            across: zero,
            down: zero,
        };
        let mut total = 0.0;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let done = |steps: isize| {
                    self.neighbor(index, dx * steps, dy * steps)
                        .and_then(|near| self.nodes[near])
                        .filter(|node| node.done)
                };
                if (dx, dy) == (0, 0) {
                    continue;
                }
                let Some(node) = done(1) else { continue };
                let mut frame = node.frame;
                let mut turn = Frame {
                    position: zero,
                    across: zero,
                    down: zero,
                };
                if let Some(before) = done(2) {
                    turn.across = frame.across - before.frame.across;
                    turn.down = frame.down - before.frame.down;
                }
                let (u, v) = (-dx as f32 * self.spacing, -dy as f32 * self.spacing);
                frame.position +=
                    (frame.across + turn.across / 2.0) * u + (frame.down + turn.down / 2.0) * v;
                frame.across += turn.across;
                frame.down += turn.down;
                let weight = 1.0 / ((node.cost + 0.02) * (dx * dx + dy * dy) as f32);
                sum.position += frame.position * weight;
                sum.across += frame.across * weight;
                sum.down += frame.down * weight;
                total += weight;
            }
        }
        (total > 0.0).then(|| Frame {
            position: sum.position / total,
            across: sum.across / total,
            down: sum.down / total,
        })
    }

    /// Moves a frame so that the edges around it fall on module boundaries.
    fn fit(&self, u: f32, v: f32, mut frame: Frame) -> (Frame, f32) {
        let radius = self.stiffness.reach * self.module;
        let mut cost = 1.0;
        for _ in 0..2 {
            let Some((to_u, to_v)) = frame.inverse() else {
                return (frame, 1.0);
            };
            let mut fits = [Fit::new(), Fit::new()];
            for edge in self.edges.near(frame.position, radius) {
                let offset = edge.position - frame.position;
                let near = 1.0 - offset.dot(offset) / (radius * radius);
                if near <= 0.0 {
                    continue;
                }
                // The gradient in module coordinates tells which kind of boundary it is.
                let along_u = edge.gradient.dot(frame.across).abs();
                let along_v = edge.gradient.dot(frame.down).abs();
                let (axis, base, map) = if along_u > 2.0 * along_v {
                    (0, u, to_u)
                } else if along_v > 2.0 * along_u {
                    (1, v, to_v)
                } else {
                    continue;
                };
                let coordinate = base + map.dot(offset);
                if coordinate < -0.4 || coordinate > self.dimension as f32 + 0.4 {
                    continue;
                }
                let residual = coordinate - coordinate.round();
                fits[axis].add(offset / self.module, residual, near);
            }
            let [fit_u, fit_v] = &fits;
            let (du, slope_u) = fit_u.solve(self.stiffness);
            let (dv, slope_v) = fit_v.solve(self.stiffness);
            let next = Frame::from_inverse(
                to_u - slope_u / self.module,
                to_v - slope_v / self.module,
                frame.position,
            );
            let Some(mut next) = next else {
                return (frame, 1.0);
            };
            next.position = next.position + next.across * du + next.down * dv;
            frame = next;
            cost = fit_u.cost(self.stiffness).max(fit_v.cost(self.stiffness));
            // Fit again only if the frame moved enough to change the outcome.
            if du.abs().max(dv.abs()) < SETTLED {
                break;
            }
        }
        (frame, cost)
    }

    /// Interpolates between the nodes. Averaging the straight line between nodes with
    /// their extrapolated frames cancels the error from curvature.
    fn positions(&self) -> Vec<Point> {
        let place = |module: usize| {
            let position = module as f32 / self.spacing;
            let index = (position as usize).min(self.side - 2);
            (index, position - index as f32)
        };
        let mut positions = Vec::with_capacity(self.dimension * self.dimension);
        for row in 0..self.dimension {
            let (y, fy) = place(row);
            for column in 0..self.dimension {
                let (x, fx) = place(column);
                let mut position = point(0.0, 0.0);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (right, down) = (fx - dx as f32, fy - dy as f32);
                    let weight = (1.0 - right.abs()) * (1.0 - down.abs());
                    if let Some(node) = &self.nodes[(y + dy) * self.side + x + dx] {
                        let frame = &node.frame;
                        let half = self.spacing / 2.0;
                        position += (frame.position
                            + frame.across * (right * half)
                            + frame.down * (down * half))
                            * weight;
                    }
                }
                positions.push(position);
            }
        }
        positions
    }
}

impl Frame {
    fn from_inverse(to_u: Point, to_v: Point, position: Point) -> Option<Self> {
        let determinant = to_u.x * to_v.y - to_u.y * to_v.x;
        (determinant.abs() > 1e-4).then(|| Self {
            position,
            across: point(to_v.y, -to_v.x) / determinant,
            down: point(-to_u.y, to_u.x) / determinant,
        })
    }
}

/// Weighted least squares for `residual = offset + slope · position`.
struct Fit {
    weight: f32,
    sum: Point,
    squares: [f32; 3],
    residual: f32,
    moment: Point,
    error: f32,
}

impl Fit {
    fn new() -> Self {
        Self {
            weight: 0.0,
            sum: point(0.0, 0.0),
            squares: [0.0; 3],
            residual: 0.0,
            moment: point(0.0, 0.0),
            error: 0.0,
        }
    }

    fn add(&mut self, position: Point, residual: f32, weight: f32) {
        self.error += weight * residual.abs();
        self.weight += weight;
        if residual.abs() > MAX_RESIDUAL {
            return;
        }
        self.sum += position * weight;
        self.squares[0] += weight * position.x * position.x;
        self.squares[1] += weight * position.x * position.y;
        self.squares[2] += weight * position.y * position.y;
        self.residual += weight * residual;
        self.moment += position * (weight * residual);
    }

    fn cost(&self, Stiffness { prior, .. }: Stiffness) -> f32 {
        (self.error + 0.25 * prior) / (self.weight + prior)
    }

    /// Returns the residual at the center and its change per module.
    fn solve(&self, Stiffness { reach, prior }: Stiffness) -> (f32, Point) {
        let a = self.weight + prior;
        let (b, c) = (self.sum.x, self.sum.y);
        let prior = prior * reach;
        let (d, e, f) = (
            self.squares[0] + prior,
            self.squares[1],
            self.squares[2] + prior,
        );
        // Symmetric 3×3 system by cofactors.
        let (c00, c01, c02) = (d * f - e * e, c * e - b * f, b * e - c * d);
        let determinant = a * c00 + b * c01 + c * c02;
        let (c11, c12, c22) = (a * f - c * c, b * c - a * e, a * d - b * b);
        let (r, x, y) = (self.residual, self.moment.x, self.moment.y);
        (
            (c00 * r + c01 * x + c02 * y) / determinant,
            point(c01 * r + c11 * x + c12 * y, c02 * r + c12 * x + c22 * y) / determinant,
        )
    }
}
