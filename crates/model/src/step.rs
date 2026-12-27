//! STEP: bodies with exact surfaces, put together from parts.

use crate::brep::{bodies, parallel, Edge, Order, Shape, Side};
use crate::geom::{Frame, V3};
use crate::mesh::{shade, Builder, Color, Piece, PLAIN};
use crate::nurbs;
use crate::part21::{Entity, File, Value};
use crate::surface::{Curve, Detail, Free, Surface};
use crate::{Env, Trouble};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// So many parts are put into their places at most.
const PARTS: usize = 300_000;

/// How long a unit is: millimetres and radians.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Units {
    length: f64,
    angle: f64,
}

/// Reads curves and surfaces.
struct Shapes<'a> {
    file: &'a File<'a>,
    units: Units,
}

impl Shapes<'_> {
    fn point(&self, id: u64) -> Option<V3> {
        let e = self.file.get(id)?;
        match e.name() {
            b"CARTESIAN_POINT" => {
                let n = e.values().get(1)?.numbers();
                let at = |i: usize| n.get(i).copied().unwrap_or(0.0) * self.units.length;
                Some(V3 { x: at(0), y: at(1), z: at(2) })
            }
            b"VERTEX_POINT" => self.point(e.values().get(1)?.id()?),
            _ => None,
        }
    }

    fn direction(&self, v: Option<&Value>) -> Option<V3> {
        let n = self.file.of(v?.id()?, "DIRECTION")?.get(1)?.numbers();
        Some(V3 { x: *n.first()?, y: *n.get(1)?, z: n.get(2).copied().unwrap_or(0.0) })
    }

    fn frame(&self, id: u64) -> Option<Frame> {
        let e = self.file.get(id)?;
        let v = e.values();
        match e.name() {
            b"AXIS2_PLACEMENT_3D" | b"AXIS1_PLACEMENT" => {
                Some(Frame::new(self.point(v.get(1)?.id()?)?, self.direction(v.get(2)), self.direction(v.get(3))))
            }
            b"AXIS2_PLACEMENT_2D" => Some(Frame::new(self.point(v.get(1)?.id()?)?, None, self.direction(v.get(2)))),
            _ => self.operator(&e),
        }
    }

    /// A placement that may also change the size.
    fn operator(&self, e: &Entity) -> Option<Frame> {
        let several = e.part("CARTESIAN_TRANSFORMATION_OPERATOR").filter(|_| e.parts.len() > 1);
        let (v, z) = match several {
            Some(v) => (v, e.part("CARTESIAN_TRANSFORMATION_OPERATOR_3D").and_then(|p| p.first())),
            // The name of the thing comes first, and in some files twice.
            None if e.name().starts_with(b"CARTESIAN_TRANSFORMATION_OPERATOR") => {
                let v = e.values();
                let from = v.iter().position(|v| !matches!(v, Value::Text(_)))?;
                (&v[from..], v.get(from + 4))
            }
            None => return None,
        };
        let axis = |v: Option<&Value>| self.direction(v);
        let (x, y) = (axis(v.first()), axis(v.get(1)));
        let origin = self.point(v.get(2)?.id()?)?;
        let scale = v.get(3).and_then(Value::number).unwrap_or(1.0);
        let z = axis(z).or_else(|| Some(x?.cross(y?)));
        let f = Frame::new(origin, z, x);
        let mirrored = y.is_some_and(|y| y.dot(f.y) < 0.0);
        Some(Frame { x: f.x * scale, y: f.y * if mirrored { -scale } else { scale }, z: f.z * scale, o: origin })
    }

    fn curve(&self, id: u64, depth: usize) -> Option<Curve> {
        let e = self.file.get(id)?;
        if depth > 16 {
            return None;
        }
        if e.part("B_SPLINE_CURVE").is_some() || e.name().ends_with(b"_CURVE_WITH_KNOTS") {
            return self.spline(&e);
        }
        let v = e.values();
        let inner = |i: usize| self.curve(v.get(i)?.id()?, depth + 1);
        let frame = || self.frame(v.get(1)?.id()?);
        let length = |i: usize| Some(v.get(i)?.number()? * self.units.length);
        Some(match e.name() {
            b"LINE" => {
                let along = self.file.of(v.get(2)?.id()?, "VECTOR")?;
                let d = self.direction(along.get(1))?.unit()?;
                Curve::Line(self.point(v.get(1)?.id()?)?, d * (along.get(2)?.number()? * self.units.length))
            }
            b"CIRCLE" => Curve::Circle(frame()?, length(2)?, length(2)?),
            b"ELLIPSE" => Curve::Circle(frame()?, length(2)?, length(3)?),
            b"PARABOLA" => Curve::Parabola(frame()?, length(2)?),
            b"HYPERBOLA" => Curve::Hyperbola(frame()?, length(2)?, length(3)?),
            b"POLYLINE" => {
                let mut points: Vec<V3> = v.get(1)?.ids().map(|p| self.point(p)).collect::<Option<_>>()?;
                points.dedup();
                (points.len() > 1).then_some(Curve::Chain(points))?
            }
            b"BEZIER_CURVE" | b"UNIFORM_CURVE" | b"QUASI_UNIFORM_CURVE" => self.spline(&e)?,
            b"SURFACE_CURVE" | b"SEAM_CURVE" | b"INTERSECTION_CURVE" | b"BOUNDED_SURFACE_CURVE" => inner(1)?,
            b"TRIMMED_CURVE" => {
                let c = inner(1)?;
                let is_round = matches!(c, Curve::Circle(..));
                let trim = |i: usize| -> Option<f64> {
                    let list = v.get(i)?.list();
                    // Points are safer than parameters, which depend on units.
                    let at = list.iter().find_map(Value::id).and_then(|p| self.point(p));
                    let unit = match &c {
                        Curve::Circle(..) => self.units.angle,
                        _ => 1.0,
                    };
                    at.map(|p| c.find(p)).or_else(|| Some(list.iter().find_map(Value::number)? * unit))
                };
                let (a, mut b) = (trim(2)?, trim(3)?);
                let same = v.get(4)?.is_true();
                if let (true, period) = (is_round, std::f64::consts::TAU) {
                    let ahead = (b - a).rem_euclid(period);
                    b = match (ahead < 1e-9, same) {
                        (true, true) => a + period,
                        (true, false) => a - period,
                        (_, true) => a + ahead,
                        (_, false) => a + ahead - period,
                    };
                }
                Curve::Part(Box::new(c), a, b)
            }
            b"COMPOSITE_CURVE" => {
                let mut list = Vec::new();
                for part in v.get(1)?.ids() {
                    let part = self.file.get(part)?;
                    let c = self.curve(part.values().get(2)?.id()?, depth + 1)?;
                    let (a, b) = c.domain()?;
                    list.push(if part.values().get(1)?.is_true() { c } else { Curve::Part(Box::new(c), b, a) });
                }
                (!list.is_empty()).then_some(Curve::Joined(list))?
            }
            _ => return None,
        })
    }

    /// Knots with the number of their repetitions.
    fn knots(times: &Value, values: &Value) -> Vec<f64> {
        let (times, values) = (times.numbers(), values.numbers());
        times.iter().zip(values).flat_map(|(n, k)| std::iter::repeat_n(k, n.clamp(0.0, 64.0) as usize)).collect()
    }

    fn spline(&self, e: &Entity) -> Option<Curve> {
        // In a simple record the name comes first and everything is in a row.
        let (v, at) = match e.part("B_SPLINE_CURVE") {
            Some(v) => (v, 0),
            None => (e.values(), 1),
        };
        let degree = v.get(at)?.number()? as usize;
        let points: Vec<V3> = v.get(at + 1)?.ids().map(|p| self.point(p)).collect::<Option<_>>()?;
        let knots = match (at, e.part("B_SPLINE_CURVE_WITH_KNOTS")) {
            (0, Some(k)) => Self::knots(k.first()?, k.get(1)?),
            (1, Some(k)) => Self::knots(k.get(6)?, k.get(7)?),
            _ => plain_knots(e, "_CURVE", degree, points.len()),
        };
        let weights = e.part("RATIONAL_B_SPLINE_CURVE").and_then(|w| Some(w.first()?.numbers()));
        Some(Curve::Nurbs(nurbs::Curve::new(degree, knots, &points, weights.as_deref())?))
    }

    fn surface(&self, id: u64, depth: usize) -> Option<Surface> {
        let e = self.file.get(id)?;
        if depth > 16 {
            return None;
        }
        if e.part("B_SPLINE_SURFACE").is_some() || e.name().ends_with(b"_SURFACE_WITH_KNOTS") {
            return self.spline_surface(&e);
        }
        let v = e.values();
        let frame = || self.frame(v.get(1)?.id()?);
        let length = |i: usize| Some(v.get(i)?.number()? * self.units.length);
        Some(match e.name() {
            b"PLANE" => Surface::Plane(frame()?),
            b"CYLINDRICAL_SURFACE" => Surface::Cylinder(frame()?, length(2)?),
            b"CONICAL_SURFACE" => Surface::Cone(frame()?, length(2)?, (v.get(3)?.number()? * self.units.angle).tan()),
            b"SPHERICAL_SURFACE" => Surface::Sphere(frame()?, length(2)?),
            b"TOROIDAL_SURFACE" | b"DEGENERATE_TOROIDAL_SURFACE" => Surface::Torus(frame()?, length(2)?, length(3)?),
            b"SURFACE_OF_LINEAR_EXTRUSION" => {
                let along = self.file.of(v.get(2)?.id()?, "VECTOR")?;
                let d = self.direction(along.get(1))?.unit()?;
                Surface::Extrusion(self.curve(v.get(1)?.id()?, 0)?, d * (along.get(2)?.number()? * self.units.length))
            }
            b"SURFACE_OF_REVOLUTION" => {
                Surface::Revolution(self.curve(v.get(1)?.id()?, 0)?, self.frame(v.get(2)?.id()?)?)
            }
            b"BEZIER_SURFACE" | b"UNIFORM_SURFACE" | b"QUASI_UNIFORM_SURFACE" => self.spline_surface(&e)?,
            b"RECTANGULAR_TRIMMED_SURFACE" | b"CURVE_BOUNDED_SURFACE" => self.surface(v.get(1)?.id()?, depth + 1)?,
            b"OFFSET_SURFACE" => Surface::Offset(Box::new(self.surface(v.get(1)?.id()?, depth + 1)?), length(2)?),
            _ => return None,
        })
    }

    fn spline_surface(&self, e: &Entity) -> Option<Surface> {
        let (v, at) = match e.part("B_SPLINE_SURFACE") {
            Some(v) => (v, 0),
            None => (e.values(), 1),
        };
        let degree = (v.get(at)?.number()? as usize, v.get(at + 1)?.number()? as usize);
        let rows: Vec<Vec<V3>> =
            v.get(at + 2)?.list().iter().map(|r| r.ids().map(|p| self.point(p)).collect()).collect::<Option<_>>()?;
        let knots = match (at, e.part("B_SPLINE_SURFACE_WITH_KNOTS")) {
            (0, Some(k)) => (Self::knots(k.first()?, k.get(2)?), Self::knots(k.get(1)?, k.get(3)?)),
            (1, Some(k)) => (Self::knots(k.get(8)?, k.get(10)?), Self::knots(k.get(9)?, k.get(11)?)),
            _ => (plain_knots(e, "_SURFACE", degree.0, rows.len()), plain_knots(e, "_SURFACE", degree.1, rows.first()?.len())),
        };
        let weights: Option<Vec<Vec<f64>>> =
            e.part("RATIONAL_B_SPLINE_SURFACE").and_then(|w| Some(w.first()?.list().iter().map(Value::numbers).collect()));
        Some(Surface::Nurbs(Box::new(Free::new(nurbs::Surface::new(degree, knots, &rows, weights.as_deref())?))))
    }

    fn edge(&self, id: u64) -> Option<Edge> {
        let e = self.file.get(id)?;
        let v = e.values();
        let (a, b) = (self.point(v.get(1)?.id()?)?, self.point(v.get(2)?.id()?)?);
        let curve = v.get(3).and_then(Value::id).and_then(|c| self.curve(c, 0));
        Some(match curve {
            Some(c) => Edge::new(c, a, b, v.get(4).is_none_or(Value::is_true)),
            None => Edge::straight(a, b),
        })
    }

    /// The edges around a part of a face.
    fn sides(&self, id: u64, known: &mut HashMap<u64, Arc<Edge>>) -> Option<Vec<Side>> {
        let bound = self.file.get(id)?;
        let v = bound.values();
        let line = self.file.get(v.get(1)?.id()?)?;
        let mut out: Vec<Side> = Vec::new();
        match line.name() {
            b"EDGE_LOOP" => {
                for id in line.values().get(1)?.ids() {
                    let e = self.file.get(id)?;
                    let (edge, forward) = match e.name() {
                        b"ORIENTED_EDGE" => (e.values().get(3)?.id()?, e.values().get(4)?.is_true()),
                        _ => (id, true),
                    };
                    let known = match known.get(&edge) {
                        Some(e) => e.clone(),
                        None => {
                            let e = Arc::new(self.edge(edge)?);
                            known.insert(edge, e.clone());
                            e
                        }
                    };
                    out.push((known, edge, forward));
                }
            }
            b"POLY_LOOP" => {
                let ids: Vec<u64> = line.values().get(1)?.ids().collect();
                for i in 0..ids.len() {
                    let (a, b) = (ids[i], ids[(i + 1) % ids.len()]);
                    let edge = Edge::straight(self.point(a.min(b))?, self.point(a.max(b))?);
                    out.push((Arc::new(edge), 1 << 63 | a.min(b) << 31 | a.max(b), a < b));
                }
            }
            // Only a point.
            _ => {}
        }
        if !v.get(2)?.is_true() {
            out.reverse();
            out.iter_mut().for_each(|s| s.2 = !s.2);
        }
        Some(out)
    }

    fn face(&self, id: u64, color: Option<Color>, known: &mut HashMap<u64, Arc<Edge>>) -> Option<Shape> {
        let e = self.file.get(id)?;
        let v = e.values();
        if e.name() == b"ORIENTED_FACE" {
            return self.face(v.get(2)?.id()?, color, known);
        }
        let loops: Vec<Vec<Side>> = v.get(1)?.ids().map(|b| self.sides(b, known)).collect::<Option<_>>()?;
        let surface = match v.get(2).and_then(Value::id) {
            Some(s) => self.surface(s, 0)?,
            // A plane that nobody has written down.
            None => {
                let detail = Detail { gap: f64::INFINITY, angle: 1.0 };
                let corners: Vec<V3> = loops.first()?.iter().map(|s| s.0.points(&detail)[if s.2 { 0 } else { 1 }]).collect();
                let first = *corners.first()?;
                let normal = corners.windows(2).fold(V3::ZERO, |n, w| n + (w[0] - first).cross(w[1] - first));
                Surface::Plane(Frame::new(first, Some(normal), None))
            }
        };
        Some(Shape { surface, same: v.get(3).is_none_or(Value::is_true), loops, color, order: Order::Sides })
    }
}

/// Knots for the ways to write splines where they are left out.
fn plain_knots(e: &Entity, end: &str, degree: usize, count: usize) -> Vec<f64> {
    let is = |start: &str| e.part(&format!("{start}{end}")).is_some();
    if is("BEZIER") && degree > 0 {
        let parts = (count - 1) / degree;
        return (0..=parts).flat_map(|i| std::iter::repeat_n(i as f64, if i == 0 || i == parts { degree + 1 } else { degree })).collect();
    }
    nurbs::even_knots(degree, count, !is("UNIFORM"))
}

/// Colours that have a name instead of numbers.
fn named(name: &[u8]) -> Option<Color> {
    Some(match name {
        b"red" => [255, 0, 0],
        b"green" => [0, 255, 0],
        b"blue" => [0, 0, 255],
        b"yellow" => [255, 255, 0],
        b"magenta" => [255, 0, 255],
        b"cyan" => [0, 255, 255],
        b"black" => [0, 0, 0],
        b"white" => [255, 255, 255],
        _ => return None,
    })
}

struct Looks {
    colors: HashMap<u64, Color>,
    hidden: HashSet<u64>,
}

impl Looks {
    fn read(file: &File) -> Looks {
        let mut looks = Looks { colors: HashMap::new(), hidden: HashSet::new() };
        let hidden: HashSet<u64> =
            file.all("INVISIBILITY").iter().filter_map(|i| file.get(*i)).flat_map(|e| e.values().first().map(|v| v.ids().collect::<Vec<_>>()).unwrap_or_default()).collect();
        for layer in file.all("PRESENTATION_LAYER_ASSIGNMENT").iter().filter(|l| hidden.contains(l)) {
            looks.hidden.extend(file.get(*layer).iter().filter_map(|e| e.values().get(2)).flat_map(Value::ids));
        }
        let mut known = HashMap::new();
        for name in ["STYLED_ITEM", "OVER_RIDING_STYLED_ITEM"] {
            for id in file.all(name) {
                let Some(e) = file.get(*id) else { continue };
                // Written in one row, or in parts for the drawings of a program.
                let (styles, item) = match e.part("STYLED_ITEM") {
                    Some([styles, item]) => (styles, item),
                    Some(v) if v.len() > 2 => (&v[1], &v[2]),
                    _ if e.values().len() > 2 => (&e.values()[1], &e.values()[2]),
                    _ => continue,
                };
                let Some(item) = item.id() else { continue };
                if hidden.contains(id) {
                    looks.hidden.insert(item);
                }
                let found = styles.ids().find_map(|s| color(file, s, 0, &mut known));
                looks.colors.extend(found.map(|c| (item, c)));
            }
        }
        looks
    }
}

/// The first colour of a style that is not one of lines or points.
fn color(file: &File, id: u64, depth: usize, known: &mut HashMap<u64, Option<Color>>) -> Option<Color> {
    if let Some(c) = known.get(&id) {
        return *c;
    }
    let e = file.get(id)?;
    let v = e.values();
    let found = match e.name() {
        b"COLOUR_RGB" => (|| Some(shade([v.get(1)?.number()?, v.get(2)?.number()?, v.get(3)?.number()?])))(),
        b"DRAUGHTING_PRE_DEFINED_COLOUR" | b"PRE_DEFINED_COLOUR" => match v.first() {
            Some(Value::Text(name)) => named(name),
            _ => None,
        },
        b"CURVE_STYLE" | b"POINT_STYLE" | b"SURFACE_STYLE_BOUNDARY" | b"SURFACE_STYLE_PARAMETER_LINE" => None,
        b"SURFACE_STYLE_SILHOUETTE" | b"SURFACE_STYLE_SEGMENTATION_CURVE" | b"SURFACE_STYLE_CONTROL_GRID" => None,
        _ if depth > 10 => None,
        _ => {
            let below = v.iter().flat_map(|v| v.id().into_iter().chain(v.ids()));
            below.collect::<Vec<_>>().into_iter().find_map(|r| color(file, r, depth + 1, known))
        }
    };
    known.insert(id, found);
    found
}

/// A unit of length in millimetres, or an angle in radians.
fn unit(file: &File, id: u64, depth: usize) -> Option<f64> {
    let e = file.get(id)?;
    if let Some(si) = e.part("SI_UNIT") {
        // The name may stand in the same row as the dimensions.
        let words: Vec<&[u8]> = si.iter().filter_map(|v| if let Value::Word(w) = v { Some(*w) } else { None }).collect();
        let prefix = match words.first()? {
            _ if words.len() < 2 => 1.0,
            w if *w == b"MICRO" => 1e-6,
            w if *w == b"MILLI" => 1e-3,
            w if *w == b"CENTI" => 1e-2,
            w if *w == b"DECI" => 1e-1,
            w if *w == b"NANO" => 1e-9,
            w if *w == b"DECA" => 1e1,
            w if *w == b"HECTO" => 1e2,
            w if *w == b"KILO" => 1e3,
            _ => 1.0,
        };
        return Some(if e.part("LENGTH_UNIT").is_some() || words.contains(&&b"METRE"[..]) { prefix * 1e3 } else { prefix });
    }
    let v = e.part("CONVERSION_BASED_UNIT").filter(|_| depth < 8)?;
    let measure = file.get(v.iter().rev().find_map(Value::id)?)?;
    let v = measure.part("MEASURE_WITH_UNIT").filter(|v| v.len() > 1).unwrap_or(measure.values());
    Some(v.first()?.number()? * unit(file, v.get(1)?.id()?, depth + 1)?)
}

fn units(file: &File, context: u64) -> Option<Units> {
    let e = file.get(context)?;
    let mut out = Units { length: 1.0, angle: 1.0 };
    for id in e.part("GLOBAL_UNIT_ASSIGNED_CONTEXT")?.iter().flat_map(Value::ids) {
        let Some(e) = file.get(id) else { continue };
        let value = unit(file, id, 0).filter(|v| *v > 0.0 && v.is_finite());
        match value {
            Some(v) if e.part("LENGTH_UNIT").is_some() => out.length = v,
            Some(v) if e.part("PLANE_ANGLE_UNIT").is_some() => out.angle = v,
            _ => {}
        }
    }
    Some(out)
}

/// Something that is put into a representation.
struct Child {
    rep: u64,
    place: Frame,
    color: Option<Color>,
}

/// How the parts belong together.
struct Tree<'a> {
    file: &'a File<'a>,
    looks: &'a Looks,
    units: HashMap<u64, Units>,
    /// What stands in every representation.
    items: HashMap<u64, Vec<u64>>,
    /// Others that describe the same part.
    same: HashMap<u64, Vec<u64>>,
    children: HashMap<u64, Vec<Child>>,
    /// The bodies with their placements.
    out: Vec<(u64, Units, Frame, Option<Color>)>,
    seen: usize,
}

const USUAL: Units = Units { length: 1.0, angle: 1.0 };

impl<'a> Tree<'a> {
    fn read(file: &'a File<'a>, looks: &'a Looks) -> Tree<'a> {
        let mut tree = Tree {
            file,
            looks,
            units: HashMap::new(),
            items: HashMap::new(),
            same: HashMap::new(),
            children: HashMap::new(),
            out: Vec::new(),
            seen: 0,
        };
        let mut known: HashMap<u64, Units> = HashMap::new();
        let reps = file.names().filter(|(n, _)| n.ends_with(b"SHAPE_REPRESENTATION") && !n.starts_with(b"CONTEXT_"));
        let mapped = file.all("REPRESENTATION_MAP").iter().filter_map(|m| file.get(*m)?.values().get(1)?.id());
        for id in reps.flat_map(|(_, ids)| ids.iter().copied()).chain(mapped) {
            let Some(e) = file.get(id) else { continue };
            let v = e.part("REPRESENTATION").filter(|v| v.len() > 2).unwrap_or(e.values());
            let context = v.get(2).and_then(Value::id);
            let u = context.map(|c| *known.entry(c).or_insert_with(|| units(file, c).unwrap_or(USUAL)));
            tree.units.insert(id, u.unwrap_or(USUAL));
            tree.items.insert(id, v.get(1).map(|v| v.ids().collect()).unwrap_or_default());
        }
        for id in file.all("SHAPE_REPRESENTATION_RELATIONSHIP") {
            let Some(e) = file.get(*id).filter(|e| e.part("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION").is_none()) else { continue };
            let v = e.part("REPRESENTATION_RELATIONSHIP").unwrap_or(e.values());
            if let (Some(a), Some(b)) = (v.get(2).and_then(Value::id), v.get(3).and_then(Value::id)) {
                tree.same.entry(a).or_default().push(b);
                tree.same.entry(b).or_default().push(a);
            }
        }
        tree.assemblies();
        // Parts that are used by their picture.
        let mut mapped = Vec::new();
        for (rep, items) in &tree.items {
            for item in items.iter().filter(|i| file.name(**i) == b"MAPPED_ITEM" && !looks.hidden.contains(i)) {
                mapped.extend(tree.mapped(*rep, *item).map(|c| (*rep, c)));
            }
        }
        for (rep, child) in mapped {
            tree.children.entry(rep).or_default().push(child);
        }
        tree
    }

    fn shapes(&self, rep: u64) -> Shapes<'a> {
        Shapes { file: self.file, units: self.units.get(&rep).copied().unwrap_or(USUAL) }
    }

    fn mapped(&self, rep: u64, item: u64) -> Option<Child> {
        let e = self.file.get(item)?;
        let map = self.file.of(e.values().get(1)?.id()?, "REPRESENTATION_MAP")?;
        let inner = map.get(1)?.id()?;
        let from = self.shapes(inner).frame(map.first()?.id()?)?;
        let target = e.values().get(2)?.id()?;
        let to = self.shapes(rep).frame(target)?;
        Some(Child { rep: inner, place: to.then(&from.inverse()?), color: self.looks.colors.get(&item).copied() })
    }

    fn assemblies(&mut self) {
        let file = self.file;
        // Which representation belongs to a product.
        let mut of_product: HashMap<u64, Vec<u64>> = HashMap::new();
        for id in file.all("SHAPE_DEFINITION_REPRESENTATION") {
            let Some(e) = file.get(*id) else { continue };
            let product = (|| file.get(e.values().first()?.id()?)?.values().get(2)?.id())();
            if let (Some(p), Some(r)) = (product, e.values().get(1).and_then(Value::id)) {
                of_product.entry(p).or_default().push(r);
            }
        }
        // Which of both is the part that is put into the other one.
        let mut inner: HashMap<u64, (u64, u64)> = HashMap::new();
        for id in file.all("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION") {
            let use_of = || {
                let e = file.get(*id)?;
                let relation = e.values().first()?.id()?;
                let usage = file.get(e.values().get(1)?.id()?)?.values().get(2)?.id()?;
                let usage = file.get(usage)?;
                Some((relation, (usage.values().get(3)?.id()?, usage.values().get(4)?.id()?)))
            };
            inner.extend(use_of());
        }
        for id in file.all("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION") {
            let child = || {
                let e = file.get(*id)?;
                let relation = e.part("REPRESENTATION_RELATIONSHIP").filter(|v| v.len() > 3).unwrap_or(e.values());
                let (a, b) = (relation.get(2)?.id()?, relation.get(3)?.id()?);
                let way = e.part("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION")?.last()?.id()?;
                let way = file.get(way)?;
                let is = |rep: u64, product: u64| of_product.get(&product).is_some_and(|r| r.contains(&rep));
                // Some programs write them the other way round.
                let swapped = inner.get(id).is_some_and(|(outer, part)| is(a, *outer) && is(b, *part) && !(is(a, *part) && is(b, *outer)));
                let (part, whole) = if swapped { (b, a) } else { (a, b) };
                let place = if way.part("ITEM_DEFINED_TRANSFORMATION").is_some() {
                    let v = way.values();
                    let (from, to) = (v.get(2)?.id()?, v.get(3)?.id()?);
                    let (from, to) = if swapped { (to, from) } else { (from, to) };
                    let from = self.shapes(part).frame(from)?;
                    self.shapes(whole).frame(to)?.then(&from.inverse()?)
                } else {
                    self.shapes(whole).operator(&way)?
                };
                Some((whole, Child { rep: part, place, color: None }))
            };
            if let Some((whole, child)) = child() {
                self.children.entry(whole).or_default().push(child);
            }
        }
    }

    /// All representations that describe the same part.
    fn group(&self, rep: u64) -> Vec<u64> {
        let mut out = vec![rep];
        let mut next = 0;
        while next < out.len() {
            for other in self.same.get(&out[next]).into_iter().flatten() {
                if !out.contains(other) {
                    out.push(*other);
                }
            }
            next += 1;
        }
        out
    }

    fn show(&mut self, rep: u64, place: &Frame, color: Option<Color>, above: &mut Vec<u64>) {
        self.seen += 1;
        if above.len() > 60 || self.seen > PARTS || above.contains(&rep) {
            return;
        }
        let group = self.group(rep);
        above.extend(&group);
        let mut shown = HashSet::new();
        for r in &group {
            let color = self.looks.colors.get(r).copied().or(color);
            if self.looks.hidden.contains(r) {
                continue;
            }
            let units = self.units.get(r).copied().unwrap_or(USUAL);
            for item in self.items.get(r).into_iter().flatten() {
                if !self.looks.hidden.contains(item) && is_body(self.file.name(*item)) && shown.insert(*item) {
                    self.out.push((*item, units, *place, color));
                }
            }
            let children: Vec<(u64, Frame, Option<Color>)> =
                self.children.get(r).into_iter().flatten().map(|c| (c.rep, place.then(&c.place), c.color.or(color))).collect();
            for (rep, place, color) in children {
                self.show(rep, &place, color, above);
            }
        }
        above.truncate(above.len() - group.len());
    }

    fn show_all(&mut self) {
        let mut inner: HashSet<u64> = HashSet::new();
        for child in self.children.values().flatten() {
            if !inner.contains(&child.rep) {
                inner.extend(self.group(child.rep));
            }
        }
        let mut roots: Vec<u64> = self.items.keys().copied().filter(|r| !inner.contains(r)).collect();
        roots.sort_unstable();
        let mut done = HashSet::new();
        for rep in roots {
            if done.insert(rep) {
                done.extend(self.group(rep));
                self.show(rep, &Frame::HERE, None, &mut Vec::new());
            }
        }
    }
}

const BODIES: [&str; 26] = [
    "MANIFOLD_SOLID_BREP",
    "BREP_WITH_VOIDS",
    "FACETED_BREP",
    "SHELL_BASED_SURFACE_MODEL",
    "FACE_BASED_SURFACE_MODEL",
    "TESSELLATED_SOLID",
    "TESSELLATED_SHELL",
    "TRIANGULATED_FACE",
    "COMPLEX_TRIANGULATED_FACE",
    "TRIANGULATED_SURFACE_SET",
    "COMPLEX_TRIANGULATED_SURFACE_SET",
    "TESSELLATED_GEOMETRIC_SET",
    "GEOMETRIC_SET",
    "GEOMETRIC_CURVE_SET",
    "EDGE_BASED_WIREFRAME_MODEL",
    "SHELL_BASED_WIREFRAME_MODEL",
    "CLOSED_SHELL",
    "OPEN_SHELL",
    "CONNECTED_FACE_SET",
    "ADVANCED_FACE",
    "FACE_SURFACE",
    "TRIMMED_CURVE",
    "COMPOSITE_CURVE",
    "POLYLINE",
    "B_SPLINE_CURVE_WITH_KNOTS",
    "CIRCLE",
];

fn is_body(name: &[u8]) -> bool {
    // Splines that are several things at once begin with this one.
    BODIES.iter().any(|b| b.as_bytes() == name) || name == b"BOUNDED_CURVE"
}

/// What a body is made of.
#[derive(Default)]
struct Parts {
    faces: Vec<(u64, Option<Color>)>,
    /// Edges and curves without faces.
    wires: Vec<u64>,
    meshes: Vec<(u64, Option<Color>)>,
    points: Vec<u64>,
}

fn parts(file: &File, looks: &Looks, id: u64, color: Option<Color>, depth: usize, out: &mut Parts) {
    if depth > 12 || looks.hidden.contains(&id) {
        return;
    }
    let Some(e) = file.get(id) else { return };
    let color = looks.colors.get(&id).copied().or(color);
    let name = e.name();
    match name {
        b"ADVANCED_FACE" | b"FACE_SURFACE" | b"ORIENTED_FACE" | b"FACE" => {
            // The colour may belong to the face that is turned here.
            let inner = e.values().get(2).and_then(Value::id).filter(|_| name == b"ORIENTED_FACE");
            out.faces.push((id, inner.and_then(|i| looks.colors.get(&i).copied()).or(color)));
        }
        b"TRIANGULATED_FACE" | b"COMPLEX_TRIANGULATED_FACE" | b"TRIANGULATED_SURFACE_SET" | b"COMPLEX_TRIANGULATED_SURFACE_SET"
        | b"TESSELLATED_CURVE_SET" => out.meshes.push((id, color)),
        b"EDGE_CURVE" | b"ORIENTED_EDGE" => out.wires.push(id),
        b"CARTESIAN_POINT" => out.points.push(id),
        b"TESSELLATED_SOLID" | b"TESSELLATED_SHELL" => {
            e.values().get(1).into_iter().flat_map(Value::ids).for_each(|i| parts(file, looks, i, color, depth + 1, out));
        }
        b"MANIFOLD_SOLID_BREP" | b"BREP_WITH_VOIDS" | b"FACETED_BREP" | b"SHELL_BASED_SURFACE_MODEL" | b"FACE_BASED_SURFACE_MODEL"
        | b"TESSELLATED_GEOMETRIC_SET" | b"GEOMETRIC_SET" | b"GEOMETRIC_CURVE_SET" | b"EDGE_BASED_WIREFRAME_MODEL"
        | b"SHELL_BASED_WIREFRAME_MODEL" | b"CLOSED_SHELL" | b"OPEN_SHELL" | b"ORIENTED_CLOSED_SHELL" | b"ORIENTED_OPEN_SHELL"
        | b"CONNECTED_FACE_SET" | b"CONNECTED_EDGE_SET" | b"WIRE_SHELL" | b"EDGE_LOOP" => {
            let below = e.values().iter().flat_map(|v| v.id().into_iter().chain(v.ids()));
            below.for_each(|i| parts(file, looks, i, color, depth + 1, out));
        }
        // Parts of a body that is several things at once.
        _ if e.parts.iter().any(|p| matches!(p.0, b"MANIFOLD_SOLID_BREP" | b"BREP_WITH_VOIDS" | b"FACETED_BREP")) => {
            let below = e.parts.iter().flat_map(|p| &p.1).flat_map(|v| v.id().into_iter().chain(v.ids()));
            below.for_each(|i| parts(file, looks, i, color, depth + 1, out));
        }
        _ => out.wires.push(id),
    }
}

/// Triangles that stand in the file as they are.
fn triangles(shapes: &Shapes, id: u64) -> Option<Piece> {
    let e = shapes.file.get(id)?;
    let v = e.values();
    let list = shapes.file.of(v.get(1)?.id()?, "COORDINATES_LIST")?;
    let k = shapes.units.length;
    let points: Vec<V3> = list
        .last()?
        .list()
        .iter()
        .map(|p| p.numbers())
        .map(|p| Some(V3 { x: p.first()? * k, y: p.get(1)? * k, z: p.get(2)? * k }))
        .collect::<Option<_>>()?;
    let mut piece = Piece::default();
    if e.name() == b"TESSELLATED_CURVE_SET" {
        let lines = v.get(2)?.list().iter().map(Value::numbers);
        piece.lines = lines.flat_map(|l| l.windows(2).map(|w| [w[0] as u32 - 1, w[1] as u32 - 1]).collect::<Vec<_>>()).collect();
        piece.points = points;
        return Some(piece);
    }
    // Faces know the surface they stand for, the others do not.
    let at = if e.name().ends_with(b"_FACE") { 5 } else { 4 };
    let order = v.get(at)?.numbers();
    let point = |n: f64| -> Option<u32> {
        let n = n as usize;
        let n = if order.is_empty() { n as u32 } else { *order.get(n.checked_sub(1)?)? as u32 };
        n.checked_sub(1)
    };
    let lists: Vec<Vec<f64>> = v.get(at + 1)?.list().iter().map(Value::numbers).collect();
    if e.name().starts_with(b"COMPLEX") {
        for s in &lists {
            for (i, w) in s.windows(3).enumerate() {
                let t = [point(w[0])?, point(w[1])?, point(w[2])?];
                piece.triangles.push(if i % 2 == 0 { t } else { [t[1], t[0], t[2]] });
            }
        }
        for f in v.get(at + 2)?.list().iter().map(Value::numbers) {
            for w in f.get(1..)?.windows(2) {
                piece.triangles.push([point(f[0])?, point(w[0])?, point(w[1])?]);
            }
        }
    } else {
        for t in &lists {
            piece.triangles.push([point(*t.first()?)?, point(*t.get(1)?)?, point(*t.get(2)?)?]);
        }
    }
    piece.points = points;
    Some(piece)
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let file = &File::new(data).filter(|f| !f.is_empty()).ok_or(Trouble::Damaged)?;
    let looks = Looks::read(file);
    let mut tree = Tree::read(file, &looks);
    tree.show_all();
    let mut instances = std::mem::take(&mut tree.out);
    if instances.is_empty() {
        // Somebody has forgotten to tell what belongs to what.
        let units = file.all("GLOBAL_UNIT_ASSIGNED_CONTEXT").iter().find_map(|c| units(file, *c)).unwrap_or(USUAL);
        for names in [&BODIES[..12], &BODIES[12..16], &BODIES[16..19], &BODIES[19..21]] {
            let ids = names.iter().flat_map(|n| file.all(n));
            instances.extend(ids.filter(|i| !looks.hidden.contains(i)).map(|i| (*i, units, Frame::HERE, None)));
            if !instances.is_empty() {
                break;
            }
        }
    }
    drop(tree);
    // The same body may be used many times.
    let mut numbers: HashMap<(u64, Option<Color>, [u64; 2]), usize> = HashMap::new();
    let mut unique: Vec<(u64, Units, Option<Color>)> = Vec::new();
    let mut uses = Vec::new();
    for (item, units, place, color) in instances {
        let key = (item, color, [units.length.to_bits(), units.angle.to_bits()]);
        let n = *numbers.entry(key).or_insert_with(|| {
            unique.push((item, units, color));
            unique.len() - 1
        });
        uses.push((n, place));
    }
    let contents: Vec<Parts> = unique
        .iter()
        .map(|(item, _, color)| {
            let mut p = Parts::default();
            parts(file, &looks, *item, *color, 0, &mut p);
            p
        })
        .collect();
    let jobs: Vec<(usize, u64, Option<Color>)> =
        contents.iter().enumerate().flat_map(|(i, p)| p.faces.iter().map(move |(f, c)| (i, *f, *c))).collect();
    type Known = (usize, HashMap<u64, Arc<Edge>>);
    let shapes = parallel(jobs.len(), env.stop, |n, known: &mut Known| {
        let (i, face, color) = jobs[n];
        if known.0 != i || known.1.len() > 10_000 {
            *known = (i, HashMap::new());
        }
        let read = || Shapes { file, units: unique[i].1 }.face(face, color, &mut known.1);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok().flatten()
    });
    if env.stopped() {
        return Ok(());
    }
    let mut lost = shapes.iter().filter(|s| s.is_none()).count();
    let mut faces: Vec<Vec<Shape>> = unique.iter().map(|_| Vec::new()).collect();
    for ((i, ..), shape) in jobs.iter().zip(shapes) {
        faces[*i].extend(shape);
    }
    let plain = out.color(PLAIN);
    let (mut pieces, broken) = bodies(&faces, env.stop, plain, |c| out.color(c));
    lost += broken;
    drop(faces);
    let has_faces = pieces.iter().any(|p| !p.triangles.is_empty());
    for (i, (_, units, color)) in unique.iter().enumerate() {
        let shapes = Shapes { file, units: *units };
        let (piece, parts) = (&mut pieces[i], &contents[i]);
        for (mesh, own) in &parts.meshes {
            // The same body may stand there twice: exact and as triangles.
            let twin = has_faces && file.get(*mesh).is_some_and(|e| e.name().ends_with(b"_FACE") && e.values().get(4).is_some_and(|v| v.id().is_some()));
            if let Some(mesh) = triangles(&shapes, *mesh).filter(|_| !twin) {
                join(piece, mesh, own.or(*color).map_or(plain, |c| out.color(c)));
            }
        }
        for wire in &parts.wires {
            if let Some(line) = wire_points(&shapes, *wire) {
                let count = line.len() as u32;
                join(piece, Piece { points: line, lines: (1..count).map(|k| [k - 1, k]).collect(), ..Default::default() }, plain);
            }
        }
        if piece.triangles.is_empty() && piece.lines.is_empty() {
            piece.points = parts.points.iter().filter_map(|p| shapes.point(*p)).collect();
        }
    }
    out.unit(1.0);
    out.exact(lost);
    for (n, place) in uses {
        if env.stopped() || out.too_large {
            break;
        }
        if !pieces[n].points.is_empty() {
            out.add(&pieces[n], &place, plain);
        }
    }
    Ok(())
}

/// Adds another mesh to a piece that has directions for its triangles.
fn join(piece: &mut Piece, other: Piece, material: u32) {
    let first = piece.points.len() as u32;
    piece.points.extend(other.points);
    piece.materials.extend(std::iter::repeat_n(material, other.triangles.len()));
    piece.normals.extend(std::iter::repeat_n(crate::mesh::NONE, other.triangles.len()));
    piece.triangles.extend(other.triangles.iter().map(|t| t.map(|p| p.saturating_add(first))));
    piece.lines.extend(other.lines.iter().map(|l| l.map(|p| p.saturating_add(first))));
}

/// The points of a curve that stands alone.
fn wire_points(shapes: &Shapes, id: u64) -> Option<Vec<V3>> {
    let e = shapes.file.get(id)?;
    let edge = match e.name() {
        b"ORIENTED_EDGE" => shapes.edge(e.values().get(3)?.id()?)?,
        b"EDGE_CURVE" => shapes.edge(id)?,
        _ => {
            let curve = shapes.curve(id, 0)?;
            let (a, b) = curve.domain()?;
            Edge::part(curve, a, b)
        }
    };
    let size = edge.space().size().len();
    Some(edge.points(&Detail { gap: (size * 0.002).max(1e-9), angle: 0.2 }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::v3;
    use crate::mesh::Model;
    use crate::stl::tests::read_with;
    use std::f64::consts::PI;

    /// Writes a file row by row; the rows are named by their numbers.
    #[derive(Default)]
    struct Text(Vec<String>);

    impl Text {
        fn add(&mut self, row: impl Into<String>) -> String {
            self.0.push(row.into());
            format!("#{}", self.0.len())
        }

        fn point(&mut self, p: V3) -> String {
            self.add(format!("CARTESIAN_POINT('',({:?},{:?},{:?}))", p.x, p.y, p.z))
        }

        fn direction(&mut self, p: V3) -> String {
            self.add(format!("DIRECTION('',({:?},{:?},{:?}))", p.x, p.y, p.z))
        }

        fn frame(&mut self, o: V3, z: V3, x: V3) -> String {
            let (o, z, x) = (self.point(o), self.direction(z), self.direction(x));
            self.add(format!("AXIS2_PLACEMENT_3D('',{o},{z},{x})"))
        }

        fn vertex(&mut self, p: V3) -> String {
            let p = self.point(p);
            self.add(format!("VERTEX_POINT('',{p})"))
        }

        fn line(&mut self, a: (&str, V3), b: (&str, V3)) -> String {
            let (o, d) = (self.point(a.1), self.direction(b.1 - a.1));
            let v = self.add(format!("VECTOR('',{d},1.)"));
            let l = self.add(format!("LINE('',{o},{v})"));
            self.add(format!("EDGE_CURVE('',{},{},{l},.T.)", a.0, b.0))
        }

        fn face(&mut self, surface: &str, sides: &[(&str, bool)]) -> String {
            let sides: Vec<String> = sides
                .iter()
                .map(|(e, f)| self.add(format!("ORIENTED_EDGE('',*,*,{e},.{}.)", if *f { 'T' } else { 'F' })))
                .collect();
            let l = self.add(format!("EDGE_LOOP('',({}))", sides.join(",")));
            let b = self.add(format!("FACE_OUTER_BOUND('',{l},.T.)"));
            self.add(format!("ADVANCED_FACE('',({b}),{surface},.T.)"))
        }

        fn solid(&mut self, faces: &[String]) -> String {
            let s = self.add(format!("CLOSED_SHELL('',({}))", faces.join(",")));
            self.add(format!("MANIFOLD_SOLID_BREP('',{s})"))
        }

        fn block(&mut self, size: V3) -> String {
            let at = |i: usize| v3((i & 1) as f64 * size.x, (i >> 1 & 1) as f64 * size.y, (i >> 2) as f64 * size.z);
            let corners: Vec<String> = (0..8).map(|i| self.vertex(at(i))).collect();
            let mut edges: HashMap<(usize, usize), String> = HashMap::new();
            let mut faces = Vec::new();
            for f in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
                let mut sides = Vec::new();
                for i in 0..4 {
                    let (a, b) = (f[i], f[(i + 1) % 4]);
                    let (low, high) = (a.min(b), a.max(b));
                    let edge = edges.entry((low, high)).or_insert_with(|| self.line((&corners[low], at(low)), (&corners[high], at(high))));
                    sides.push((edge.clone(), a < b));
                }
                let (x, y) = (at(f[1]) - at(f[0]), at(f[2]) - at(f[1]));
                let frame = self.frame(at(f[0]), x.cross(y), x);
                let plane = self.add(format!("PLANE('',{frame})"));
                let sides: Vec<(&str, bool)> = sides.iter().map(|(e, f)| (e.as_str(), *f)).collect();
                faces.push(self.face(&plane, &sides));
            }
            self.solid(&faces)
        }

        fn cylinder(&mut self, r: f64, h: f64) -> String {
            let (low, high) = (v3(r, 0.0, 0.0), v3(r, 0.0, h));
            let (a, b) = (self.vertex(low), self.vertex(high));
            let seam = self.line((&a, low), (&b, high));
            let frames = [0.0, h].map(|z| self.frame(v3(0.0, 0.0, z), V3::Z, V3::X));
            let rings = [(&a, &frames[0]), (&b, &frames[1])].map(|(v, f)| {
                let c = self.add(format!("CIRCLE('',{f},{r:?})"));
                self.add(format!("EDGE_CURVE('',{v},{v},{c},.T.)"))
            });
            let side = self.add(format!("CYLINDRICAL_SURFACE('',{},{r:?})", frames[0]));
            let under = self.frame(V3::ZERO, -V3::Z, V3::X);
            let planes = [under, frames[1].clone()].map(|f| self.add(format!("PLANE('',{f})")));
            let faces = [
                self.face(&side, &[(&rings[0], true), (&seam, true), (&rings[1], false), (&seam, false)]),
                self.face(&planes[0], &[(&rings[0], false)]),
                self.face(&planes[1], &[(&rings[1], true)]),
            ];
            self.solid(&faces)
        }

        /// Millimetres, or inches that are told by means of them.
        fn context(&mut self, inches: bool) -> String {
            let mut length = self.add("(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.))");
            if inches {
                let m = self.add(format!("LENGTH_MEASURE_WITH_UNIT(LENGTH_MEASURE(25.4),{length})"));
                length = self.add(format!("(CONVERSION_BASED_UNIT('INCH',{m})LENGTH_UNIT()NAMED_UNIT(*))"));
            }
            let angle = self.add("(NAMED_UNIT(*)PLANE_ANGLE_UNIT()SI_UNIT($,.RADIAN.))");
            self.add(format!("(GEOMETRIC_REPRESENTATION_CONTEXT(3)GLOBAL_UNIT_ASSIGNED_CONTEXT(({length},{angle}))REPRESENTATION_CONTEXT('',''))"))
        }

        fn paint(&mut self, item: &str, [r, g, b]: [f64; 3]) -> String {
            let mut last = self.add(format!("COLOUR_RGB('',{r:?},{g:?},{b:?})"));
            for (before, after) in [
                ("FILL_AREA_STYLE_COLOUR('',", ")"),
                ("FILL_AREA_STYLE('',(", "))"),
                ("SURFACE_STYLE_FILL_AREA(", ")"),
                ("SURFACE_SIDE_STYLE('',(", "))"),
                ("SURFACE_STYLE_USAGE(.BOTH.,", ")"),
                ("PRESENTATION_STYLE_ASSIGNMENT((", "))"),
            ] {
                last = self.add(format!("{before}{last}{after}"));
            }
            self.add(format!("STYLED_ITEM('',({last}),{item})"))
        }

        fn read(&self) -> Result<Model, Trouble> {
            let mut out = String::from("ISO-10303-21;\nHEADER;\nFILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\nDATA;\n");
            self.0.iter().enumerate().for_each(|(i, r)| out += &format!("#{}={r};\n", i + 1));
            read_with(read, (out + "ENDSEC;\nEND-ISO-10303-21;\n").as_bytes())
        }
    }

    fn area(m: &Model) -> f64 {
        let of = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|p| V3::from(m.points[p as usize]));
            (b - a).cross(c - a).len() / 2.0
        };
        m.triangles.iter().map(of).sum()
    }

    /// How many sides of triangles have no neighbour.
    fn open(m: &Model) -> usize {
        let mut sides = HashMap::new();
        for t in &m.triangles {
            let p = t.map(|p| m.points[p as usize].map(|v| (v + 0.0).to_bits()));
            for (a, b) in [(p[0], p[1]), (p[1], p[2]), (p[2], p[0])] {
                *sides.entry((a.min(b), a.max(b))).or_insert(0) += 1;
            }
        }
        sides.values().filter(|c| **c != 2).count()
    }

    #[test]
    fn a_block_with_a_colour() {
        for (inches, k) in [(false, 1.0), (true, 25.4)] {
            let mut t = Text::default();
            let solid = t.block(v3(1.0, 2.0, 3.0));
            t.paint(&solid, [1.0, 0.0, 0.0]);
            let context = t.context(inches);
            t.add(format!("ADVANCED_BREP_SHAPE_REPRESENTATION('',({solid}),{context})"));
            let m = t.read().unwrap();
            assert_eq!((m.triangles.len(), m.lines.len(), m.lost, m.unit, m.exact), (12, 12, 0, Some(1.0), true));
            assert!(m.size.far(v3(1.0, 2.0, 3.0) * k) < 1e-6 && open(&m) == 0, "{:?}", m.size);
            assert!((area(&m) - 22.0 * k * k).abs() < 1e-2);
            assert!(m.used.iter().all(|u| m.materials[*u as usize].color == [255, 0, 0]));
        }
    }

    #[test]
    fn a_cylinder() {
        let mut t = Text::default();
        let solid = t.cylinder(5.0, 20.0);
        let context = t.context(false);
        t.add(format!("ADVANCED_BREP_SHAPE_REPRESENTATION('',({solid}),{context})"));
        let m = t.read().unwrap();
        assert_eq!((open(&m), m.lost), (0, 0));
        assert!((area(&m) / (2.0 * PI * 5.0 * 25.0) - 1.0).abs() < 0.01, "{}", area(&m));
        assert!(m.size.far(v3(10.0, 10.0, 20.0)) < 0.1, "{:?}", m.size);
    }

    #[test]
    fn parts_of_an_assembly() {
        let mut t = Text::default();
        let solid = t.block(v3(1.0, 2.0, 3.0));
        let context = t.context(false);
        let here = t.frame(V3::ZERO, V3::Z, V3::X);
        let part = t.add(format!("ADVANCED_BREP_SHAPE_REPRESENTATION('',({solid},{here}),{context})"));
        // The second one is turned: what was along X goes along Y.
        let places = [t.frame(V3::ZERO, V3::Z, V3::X), t.frame(v3(12.0, 0.0, 0.0), V3::Z, V3::Y)];
        let whole = t.add(format!("SHAPE_REPRESENTATION('',({}),{context})", places.join(",")));
        for place in &places {
            let way = t.add(format!("ITEM_DEFINED_TRANSFORMATION('','',{here},{place})"));
            t.add(format!("(REPRESENTATION_RELATIONSHIP('','',{part},{whole})REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION({way})SHAPE_REPRESENTATION_RELATIONSHIP())"));
        }
        let m = t.read().unwrap();
        assert_eq!((m.triangles.len(), open(&m)), (24, 0));
        assert!(m.size.far(v3(12.0, 2.0, 3.0)) < 1e-6, "{:?}", m.size);
    }

    #[test]
    fn what_is_not_recognized_is_counted() {
        let mut t = Text::default();
        let solid = t.block(v3(1.0, 2.0, 3.0));
        let context = t.context(false);
        t.add(format!("ADVANCED_BREP_SHAPE_REPRESENTATION('',({solid}),{context})"));
        let plane = t.0.iter_mut().find(|r| r.starts_with("PLANE")).unwrap();
        *plane = plane.replace("PLANE", "SURFACE_OF_TOMORROW");
        let m = t.read().unwrap();
        assert_eq!((m.triangles.len(), m.lost), (10, 1));
        assert!(matches!(Text::default().read(), Err(Trouble::Damaged | Trouble::Empty)));
        assert_eq!(read_with(read, b"just a text").err(), Some(Trouble::Damaged));
    }
}
