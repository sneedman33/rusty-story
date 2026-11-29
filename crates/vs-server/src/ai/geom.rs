//! Vector and cuboid math ported from `Vintagestory.API.MathTools`.
//!
//! Field names, comparison operators and rounding follow the decompiled
//! 1.22.7 sources (`Vec3d`, `Cuboidf`, `Cuboidd`, `CollisionTester`) so the
//! physics and pathfinding ports produce the same push-out results.

use std::ops::{Add, Mul, Sub};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3d {
    pub const ZERO: Vec3d = Vec3d {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn set(&mut self, x: f64, y: f64, z: f64) {
        self.x = x;
        self.y = y;
        self.z = z;
    }

    pub fn length(&self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    pub fn length_sq(&self) -> f64 {
        self.x * self.x + self.y * self.y + self.z * self.z
    }

    pub fn scale(&mut self, f: f64) {
        self.x *= f;
        self.y *= f;
        self.z *= f;
    }

    pub fn square_distance_to(&self, x: f64, y: f64, z: f64) -> f64 {
        let dx = self.x - x;
        let dy = self.y - y;
        let dz = self.z - z;
        dx * dx + dy * dy + dz * dz
    }

    pub fn distance_to(&self, other: Vec3d) -> f64 {
        self.square_distance_to(other.x, other.y, other.z).sqrt()
    }

    pub fn horizontal_square_distance_to(&self, x: f64, z: f64) -> f64 {
        let dx = self.x - x;
        let dz = self.z - z;
        dx * dx + dz * dz
    }

    /// `Vec3d.Ahead(offset, pitch, yaw)`.
    /// Note the vanilla sign convention: `X -= cos(pitch)*sin(yaw)*offset`.
    pub fn ahead(mut self, offset: f64, pitch: f32, yaw: f32) -> Self {
        let cos_pitch = pitch.cos();
        let sin_pitch = pitch.sin();
        let cos_yaw = yaw.cos();
        let sin_yaw = yaw.sin();
        self.x -= (cos_pitch * sin_yaw) as f64 * offset;
        self.y += sin_pitch as f64 * offset;
        self.z -= (cos_pitch * cos_yaw) as f64 * offset;
        self
    }

    pub fn offset(self, x: f64, y: f64, z: f64) -> Self {
        Self::new(self.x + x, self.y + y, self.z + z)
    }

    /// `Vec3d.AsBlockPos` truncates each coordinate like a C# `(int)` cast.
    pub fn as_block_pos(&self) -> (i32, i32, i32) {
        (self.x as i32, self.y as i32, self.z as i32)
    }

    pub fn normalized(self) -> Self {
        let len = self.length();
        if len > 0.0 {
            Self::new(self.x / len, self.y / len, self.z / len)
        } else {
            self
        }
    }
}

impl Add for Vec3d {
    type Output = Vec3d;
    fn add(self, rhs: Vec3d) -> Vec3d {
        Vec3d::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl Sub for Vec3d {
    type Output = Vec3d;
    fn sub(self, rhs: Vec3d) -> Vec3d {
        Vec3d::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for Vec3d {
    type Output = Vec3d;
    fn mul(self, rhs: f64) -> Vec3d {
        Vec3d::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Cuboidf {
    pub x1: f32,
    pub y1: f32,
    pub z1: f32,
    pub x2: f32,
    pub y2: f32,
    pub z2: f32,
}

impl Cuboidf {
    pub const fn new(x1: f32, y1: f32, z1: f32, x2: f32, y2: f32, z2: f32) -> Self {
        Self {
            x1,
            y1,
            z1,
            x2,
            y2,
            z2,
        }
    }

    /// `Entity.SetCollisionBox(length, height)`.
    pub fn entity_box(length: f32, height: f32) -> Self {
        Self::new(
            -length / 2.0,
            0.0,
            -length / 2.0,
            length / 2.0,
            height,
            length / 2.0,
        )
    }

    pub fn width(&self) -> f32 {
        self.x2 - self.x1
    }

    pub fn height(&self) -> f32 {
        self.y2 - self.y1
    }

    pub fn x_size(&self) -> f32 {
        self.x2 - self.x1
    }

    pub fn y_size(&self) -> f32 {
        self.y2 - self.y1
    }

    pub fn z_size(&self) -> f32 {
        self.z2 - self.z1
    }

    /// `Cuboidf.OmniNotDownGrowBy(size)`.
    pub fn omni_not_down_grow_by(mut self, size: f32) -> Self {
        self.x1 -= size;
        self.z1 -= size;
        self.x2 += size;
        self.y2 += size;
        self.z2 += size;
        self
    }

    pub fn to_double(&self) -> Cuboidd {
        Cuboidd {
            x1: self.x1 as f64,
            y1: self.y1 as f64,
            z1: self.z1 as f64,
            x2: self.x2 as f64,
            y2: self.y2 as f64,
            z2: self.z2 as f64,
        }
    }

    /// `Cuboidf.OffsetCopyDouble(x, y, z)`.
    pub fn offset_copy_double(&self, x: f64, y: f64, z: f64) -> Cuboidd {
        Cuboidd {
            x1: self.x1 as f64 + x,
            y1: self.y1 as f64 + y,
            z1: self.z1 as f64 + z,
            x2: self.x2 as f64 + x,
            y2: self.y2 as f64 + y,
            z2: self.z2 as f64 + z,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushDirection {
    None,
    Positive,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intersect {
    NoIntersect,
    Stuck,
    IntersectX,
    IntersectY,
    IntersectZ,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Cuboidd {
    pub x1: f64,
    pub y1: f64,
    pub z1: f64,
    pub x2: f64,
    pub y2: f64,
    pub z2: f64,
}

impl Cuboidd {
    pub fn set_and_translate(&mut self, rel: &Cuboidf, x: f64, y: f64, z: f64) -> &mut Self {
        self.x1 = rel.x1 as f64 + x;
        self.y1 = rel.y1 as f64 + y;
        self.z1 = rel.z1 as f64 + z;
        self.x2 = rel.x2 as f64 + x;
        self.y2 = rel.y2 as f64 + y;
        self.z2 = rel.z2 as f64 + z;
        self
    }

    pub fn from_rel(rel: &Cuboidf, pos: Vec3d) -> Self {
        let mut out = Self::default();
        out.set_and_translate(rel, pos.x, pos.y, pos.z);
        out
    }

    pub fn translate(&mut self, x: f64, y: f64, z: f64) -> &mut Self {
        self.x1 += x;
        self.y1 += y;
        self.z1 += z;
        self.x2 += x;
        self.y2 += y;
        self.z2 += z;
        self
    }

    pub fn grow_by(&mut self, dx: f64, dy: f64, dz: f64) -> &mut Self {
        self.x1 -= dx;
        self.y1 -= dy;
        self.z1 -= dz;
        self.x2 += dx;
        self.y2 += dy;
        self.z2 += dz;
        self
    }

    pub fn x_size(&self) -> f64 {
        self.x2 - self.x1
    }

    pub fn y_size(&self) -> f64 {
        self.y2 - self.y1
    }

    /// `Cuboidd.RemoveRoundingErrors`.
    pub fn remove_rounding_errors(&mut self) {
        let x1 = self.x1 * 16.0;
        let z1 = self.z1 * 16.0;
        let x2 = self.x2 * 16.0;
        let z2 = self.z2 * 16.0;
        if x1.ceil() - x1 < 1.6e-5 {
            self.x1 = x1.ceil() / 16.0;
        }
        if z1.ceil() - z1 < 1.6e-5 {
            self.z1 = z1.ceil() / 16.0;
        }
        if x2 - x2.floor() < 1.6e-5 {
            self.x2 = x2.floor() / 16.0;
        }
        if z2 - z2.floor() < 1.6e-5 {
            self.z2 = z2.floor() / 16.0;
        }
    }

    pub fn intersects(&self, other: &Cuboidd) -> bool {
        self.x2 > other.x1
            && self.x1 < other.x2
            && self.y2 > other.y1
            && self.y1 < other.y2
            && self.z2 > other.z1
            && self.z1 < other.z2
    }

    /// `Cuboidd.Intersects(Cuboidf other, Vec3d offset)`.
    pub fn intersects_offset(&self, other: &Cuboidf, ox: f64, oy: f64, oz: f64) -> bool {
        self.x2 > other.x1 as f64 + ox
            && self.x1 < other.x2 as f64 + ox
            && self.z2 > other.z1 as f64 + oz
            && self.z1 < other.z2 as f64 + oz
            && self.y2 > other.y1 as f64 + oy
            && self.y1 < round5(other.y2 as f64 + oy)
    }

    /// `Cuboidd.IntersectsOrTouches(Cuboidf other, Vec3d offset)`.
    pub fn intersects_or_touches_offset(&self, other: &Cuboidf, ox: f64, oy: f64, oz: f64) -> bool {
        self.x2 >= other.x1 as f64 + ox
            && self.x1 <= other.x2 as f64 + ox
            && self.z2 >= other.z1 as f64 + oz
            && self.z1 <= other.z2 as f64 + oz
            && self.y2 >= other.y1 as f64 + oy
            && self.y1 <= round5(other.y2 as f64 + oy)
    }

    pub fn push_out_x(&self, from: &Cuboidd, mut motx: f64, direction: &mut PushDirection) -> f64 {
        *direction = PushDirection::None;
        if from.z2 > self.z1 && from.z1 < self.z2 && from.y2 > self.y1 && from.y1 < self.y2 {
            if motx > 0.0 && from.x2 <= self.x1 && self.x1 - from.x2 < motx {
                *direction = PushDirection::Positive;
                motx = self.x1 - from.x2;
            } else if motx < 0.0 && from.x1 >= self.x2 && self.x2 - from.x1 > motx {
                *direction = PushDirection::Negative;
                motx = self.x2 - from.x1;
            }
        }
        motx
    }

    pub fn push_out_y(&self, from: &Cuboidd, mut moty: f64, direction: &mut PushDirection) -> f64 {
        *direction = PushDirection::None;
        if from.x2 > self.x1 && from.x1 < self.x2 && from.z2 > self.z1 && from.z1 < self.z2 {
            if moty > 0.0 && from.y2 <= self.y1 && self.y1 - from.y2 < moty {
                *direction = PushDirection::Positive;
                moty = self.y1 - from.y2;
            } else if moty < 0.0 && from.y1 >= self.y2 && self.y2 - from.y1 > moty {
                *direction = PushDirection::Negative;
                moty = self.y2 - from.y1;
            }
        }
        moty
    }

    pub fn push_out_z(&self, from: &Cuboidd, mut motz: f64, direction: &mut PushDirection) -> f64 {
        *direction = PushDirection::None;
        if from.x2 > self.x1 && from.x1 < self.x2 && from.y2 > self.y1 && from.y1 < self.y2 {
            if motz > 0.0 && from.z2 <= self.z1 && self.z1 - from.z2 < motz {
                *direction = PushDirection::Positive;
                motz = self.z1 - from.z2;
            } else if motz < 0.0 && from.z1 >= self.z2 && self.z2 - from.z1 > motz {
                *direction = PushDirection::Negative;
                motz = self.z2 - from.z1;
            }
        }
        motz
    }

    /// `Cuboidd.ShortestDistanceFrom(Cuboidf cuboid, BlockPos offset)`.
    pub fn shortest_distance_from_block_box(&self, cuboid: &Cuboidf, pos: (i32, i32, i32)) -> f64 {
        let ox1 = (pos.0 as f32 + cuboid.x1) as f64;
        let oy1 = (pos.1 as f32 + cuboid.y1) as f64;
        let oz1 = (pos.2 as f32 + cuboid.z1) as f64;
        let ox2 = (pos.0 as f32 + cuboid.x2) as f64;
        let oy2 = (pos.1 as f32 + cuboid.y2) as f64;
        let oz2 = (pos.2 as f32 + cuboid.z2) as f64;
        let mut cx = ox1 - ox1.clamp(self.x1, self.x2);
        let mut cy = oy1 - oy1.clamp(self.y1, self.y2);
        let mut cz = oz1 - oz1.clamp(self.z1, self.z2);
        if ox1 <= self.x1 && ox2 >= self.x2 {
            cx = 0.0;
        }
        if oy1 <= self.y1 && oy2 >= self.y2 {
            cy = 0.0;
        }
        if oz1 <= self.z1 && oz2 >= self.z2 {
            cz = 0.0;
        }
        let dx = ox2 - ox2.clamp(self.x1, self.x2);
        let dy = oy2 - oy2.clamp(self.y1, self.y2);
        let dz = oz2 - oz2.clamp(self.z1, self.z2);
        ((cx * cx).min(dx * dx) + (cy * cy).min(dy * dy) + (cz * cz).min(dz * dz)).sqrt()
    }

    /// `Cuboidd.ShortestDistanceFrom(Vec3d vec)`.
    pub fn shortest_distance_from_point(&self, p: Vec3d) -> f64 {
        let cx = p.x - p.x.clamp(self.x1, self.x2);
        let cy = p.y - p.y.clamp(self.y1, self.y2);
        let cz = p.z - p.z.clamp(self.z1, self.z2);
        (cx * cx + cy * cy + cz * cz).sqrt()
    }

    /// `Cuboidd.ShortestVerticalDistanceFrom(double y)`.
    pub fn shortest_vertical_distance_from(&self, y: f64) -> f64 {
        y - y.clamp(self.y1, self.y2)
    }

    /// `Cuboidd.ShortestHorizontalDistanceFrom(double x, double z)`.
    pub fn shortest_horizontal_distance_from(&self, x: f64, z: f64) -> f64 {
        let cx = x - x.clamp(self.x1, self.x2);
        let cz = z - z.clamp(self.z1, self.z2);
        (cx * cx + cz * cz).sqrt()
    }
}

/// `Math.Round(value, 5)` with .NET's default banker's rounding.
pub fn round5(value: f64) -> f64 {
    let scaled = value * 100_000.0;
    let rounded = scaled.round();
    let rounded = if (scaled - scaled.trunc()).abs() == 0.5 {
        // MidpointRounding.ToEven
        let floor = scaled.floor();
        if floor % 2.0 == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        rounded
    };
    rounded / 100_000.0
}

/// `CollisionTester.AabbIntersect(Cuboidd, Cuboidd, Vec3d)`.
pub fn aabb_intersect(aabb: &Cuboidd, aabb2: &Cuboidd, motion: Vec3d) -> Intersect {
    if aabb.intersects(aabb2) {
        return Intersect::Stuck;
    }
    if aabb.x1 < aabb2.x2 + motion.x
        && aabb.x2 > aabb2.x1 + motion.x
        && aabb.z1 < aabb2.z2
        && aabb.z2 > aabb2.z1
        && aabb.y1 < aabb2.y2
        && aabb.y2 > aabb2.y1
    {
        return Intersect::IntersectX;
    }
    if aabb.x1 < aabb2.x2
        && aabb.x2 > aabb2.x1
        && aabb.z1 < aabb2.z2
        && aabb.z2 > aabb2.z1
        && aabb.y1 < aabb2.y2 + motion.y
        && aabb.y2 > aabb2.y1 + motion.y
    {
        return Intersect::IntersectY;
    }
    if aabb.x1 < aabb2.x2
        && aabb.x2 > aabb2.x1
        && aabb.z1 < aabb2.z2 + motion.z
        && aabb.z2 > aabb2.z1 + motion.z
        && aabb.y1 < aabb2.y2
        && aabb.y2 > aabb2.y1
    {
        return Intersect::IntersectZ;
    }
    Intersect::NoIntersect
}

/// `GameMath.AngleRadDistance(start, end)`.
pub fn angle_rad_distance(start: f32, end: f32) -> f32 {
    use std::f32::consts::PI;
    let tau = PI * 2.0;
    ((end - start) % tau + tau + PI) % tau - PI
}

/// C# `%` on floats keeps the sign of the dividend.
pub fn cs_fmod(a: f32, b: f32) -> f32 {
    a % b
}

/// `Vec3i` facing normals in `BlockFacing.ALLFACES` index order
/// (north, east, south, west, up, down).
pub const FACE_NORMALS: [(i32, i32, i32); 6] = [
    (0, 0, -1),
    (1, 0, 0),
    (0, 0, 1),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
];

/// `BlockFacing.FromVector(x, y, z)`: face whose normal has the smallest
/// angle to the vector.
pub fn facing_from_vector(x: f64, y: f64, z: f64) -> Option<usize> {
    let len = (x * x + y * y + z * z).sqrt();
    if len == 0.0 {
        return None;
    }
    let (x, y, z) = (x / len, y / len, z / len);
    let mut smallest = std::f32::consts::PI;
    let mut best = None;
    for (i, n) in FACE_NORMALS.iter().enumerate() {
        let angle = ((n.0 as f64 * x + n.1 as f64 * y + n.2 as f64 * z) as f32).acos();
        if angle < smallest {
            smallest = angle;
            best = Some(i);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angle_distance_matches_vanilla() {
        assert!((angle_rad_distance(0.1, 6.2) - (6.2 - 0.1 - std::f32::consts::TAU)).abs() < 1e-5);
        assert!((angle_rad_distance(1.0, 2.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn push_out_y_stops_on_floor() {
        let floor = Cuboidd {
            x1: 0.0,
            y1: 0.0,
            z1: 0.0,
            x2: 1.0,
            y2: 1.0,
            z2: 1.0,
        };
        let entity = Cuboidd {
            x1: 0.2,
            y1: 1.05,
            z1: 0.2,
            x2: 0.8,
            y2: 2.0,
            z2: 0.8,
        };
        let mut dir = PushDirection::None;
        let m = floor.push_out_y(&entity, -0.2, &mut dir);
        assert_eq!(dir, PushDirection::Negative);
        assert!((m + 0.05).abs() < 1e-9);
    }
}
