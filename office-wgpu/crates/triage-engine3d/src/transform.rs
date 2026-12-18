use std::collections::HashSet;

use glam::{Mat4, Quat, Vec3};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTransform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for LocalTransform {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }
}

impl LocalTransform {
    pub fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self::from_translation(Vec3::new(x, y, z))
    }

    pub fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            ..Default::default()
        }
    }

    pub fn from_trs(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            translation,
            rotation: rotation.normalize(),
            scale,
        }
    }

    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation.normalize();
        self
    }

    pub fn with_scale(mut self, scale: Vec3) -> Self {
        self.scale = scale;
        self
    }

    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlobalTransform(pub Mat4);

impl Default for GlobalTransform {
    fn default() -> Self {
        Self(Mat4::IDENTITY)
    }
}

impl GlobalTransform {
    pub fn translation(&self) -> Vec3 {
        self.0.w_axis.truncate()
    }

    pub fn inverse_matrix(&self) -> Mat4 {
        self.0.inverse()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parent(pub hecs::Entity);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Children(pub Vec<hecs::Entity>);

/// Propagates `LocalTransform` top-down from all root entities into `GlobalTransform`.
pub fn propagate_transforms(world: &mut hecs::World) {
    let mut stack: Vec<(hecs::Entity, Mat4)> = Vec::new();
    for (entity, (_local, parent_opt)) in world.query::<(&LocalTransform, Option<&Parent>)>().iter()
    {
        let has_live_parent = parent_opt.is_some_and(|p| world.contains(p.0));
        if !has_live_parent {
            stack.push((entity, Mat4::IDENTITY));
        }
    }

    let mut visited = HashSet::with_capacity(stack.len() * 2);
    while let Some((entity, parent_mat)) = stack.pop() {
        if !visited.insert(entity) {
            continue;
        }
        let Ok(local_mat) = world
            .get::<&LocalTransform>(entity)
            .map(|local| local.matrix())
        else {
            continue;
        };
        let world_mat = parent_mat * local_mat;
        if let Ok(mut global) = world.get::<&mut GlobalTransform>(entity) {
            global.0 = world_mat;
        }
        if let Ok(children) = world.get::<&Children>(entity) {
            for &child in children.0.iter().rev() {
                stack.push((child, world_mat));
            }
        }
    }
}
