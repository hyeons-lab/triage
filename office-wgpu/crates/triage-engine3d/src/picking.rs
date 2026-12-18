use glam::Vec3;

use crate::transform::GlobalTransform;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for Aabb {
    fn default() -> Self {
        Self {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
        }
    }
}

impl Aabb {
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Self {
        let mut iter = points.into_iter();
        let Some(first) = iter.next() else {
            return Self::default();
        };
        let mut min = first;
        let mut max = first;
        for p in iter {
            min = min.min(p);
            max = max.max(p);
        }
        Self { min, max }
    }

    pub fn from_half_extents(half: Vec3) -> Self {
        Self {
            min: -half.abs(),
            max: half.abs(),
        }
    }

    pub fn expand(self, padding: Vec3) -> Self {
        let p = padding.abs();
        Self {
            min: self.min - p,
            max: self.max + p,
        }
    }

    /// Slab intersection test. Works with unnormalized `ray.dir`, returning distance `t` in units of `ray.dir`.
    pub fn intersect_ray(&self, ray: &Ray) -> Option<f32> {
        let mut tmin = 0.0_f32;
        let mut tmax = f32::INFINITY;

        for axis in 0..3 {
            let o = ray.origin[axis];
            let d = ray.dir[axis];
            let min_b = self.min[axis];
            let max_b = self.max[axis];

            if d.abs() < 1e-8 {
                if o < min_b || o > max_b {
                    return None;
                }
            } else {
                let inv_d = 1.0 / d;
                let mut t1 = (min_b - o) * inv_d;
                let mut t2 = (max_b - o) * inv_d;
                if t1 > t2 {
                    std::mem::swap(&mut t1, &mut t2);
                }
                tmin = tmin.max(t1);
                tmax = tmax.min(t2);
                if tmin > tmax {
                    return None;
                }
            }
        }
        Some(tmin)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PickCollider {
    pub local_aabb: Aabb,
    /// Higher priority beats lower priority when both overlap along the pick ray.
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pickable {
    pub id: String,
}

impl Pickable {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverHighlight {
    pub intensity: f32,
}

impl Default for HoverHighlight {
    fn default() -> Self {
        Self { intensity: 1.0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickHit {
    pub entity: hecs::Entity,
    pub id: String,
    pub distance: f32,
    pub priority: i32,
}

/// Raycasts all entities with `GlobalTransform`, `PickCollider`, and `Pickable` using exact local-space OBB testing.
pub fn raycast_pick(world: &hecs::World, ray: &Ray) -> Option<PickHit> {
    let mut best: Option<PickHit> = None;
    for (entity, (global, collider, pickable)) in world
        .query::<(&GlobalTransform, &PickCollider, &Pickable)>()
        .iter()
    {
        if global.0.determinant().abs() < 1e-8 {
            continue;
        }
        let inv = global.inverse_matrix();
        let local_ray = Ray {
            origin: inv.transform_point3(ray.origin),
            // Unnormalized so slab `t` equals world-space distance along normalized `ray.dir`.
            dir: inv.transform_vector3(ray.dir),
        };
        if let Some(dist) = collider.local_aabb.intersect_ray(&local_ray) {
            let replace = match &best {
                None => true,
                Some(cur) => {
                    collider.priority > cur.priority
                        || (collider.priority == cur.priority && dist < cur.distance)
                }
            };
            if replace {
                best = Some(PickHit {
                    entity,
                    id: pickable.id.clone(),
                    distance: dist,
                    priority: collider.priority,
                });
            }
        }
    }
    best
}
