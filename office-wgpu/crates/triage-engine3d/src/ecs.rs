use std::collections::HashSet;

use crate::animation::step_animations;
use crate::assets::{AssetServer, MaterialHandle, MeshHandle, MeshRenderer};
use crate::light::LightingRig;
use crate::picking::{HoverHighlight, PickSnapshot, snapshot_pickables};
use crate::transform::{Children, GlobalTransform, LocalTransform, Parent, propagate_transforms};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyError {
    SelfParent,
    CycleDetected,
    EntityNotFound,
}

#[derive(Default)]
pub struct EngineWorld {
    pub world: hecs::World,
    pub assets: AssetServer,
    pub lighting: LightingRig,
    pub hovered_entity: Option<hecs::Entity>,
}

impl EngineWorld {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn_empty(&mut self, local: LocalTransform) -> hecs::Entity {
        self.world.spawn((local, GlobalTransform(local.matrix())))
    }

    pub fn spawn_mesh(
        &mut self,
        local: LocalTransform,
        mesh: MeshHandle,
        material: MaterialHandle,
    ) -> hecs::Entity {
        self.spawn_mesh_with(local, MeshRenderer::new(mesh, material))
    }

    pub fn spawn_mesh_with(
        &mut self,
        local: LocalTransform,
        renderer: MeshRenderer,
    ) -> hecs::Entity {
        self.world
            .spawn((local, GlobalTransform(local.matrix()), renderer))
    }

    pub fn snapshot_pickables(&self) -> Vec<PickSnapshot> {
        snapshot_pickables(&self.world)
    }

    pub fn set_parent(
        &mut self,
        child: hecs::Entity,
        new_parent: hecs::Entity,
    ) -> Result<(), HierarchyError> {
        if child == new_parent {
            return Err(HierarchyError::SelfParent);
        }
        if !self.world.contains(child) || !self.world.contains(new_parent) {
            return Err(HierarchyError::EntityNotFound);
        }

        // Walk ancestors from `new_parent` to root to reject any cycle before mutating.
        let mut cursor = Some(new_parent);
        let mut guard = HashSet::new();
        while let Some(curr) = cursor {
            if curr == child {
                return Err(HierarchyError::CycleDetected);
            }
            if !guard.insert(curr) {
                return Err(HierarchyError::CycleDetected);
            }
            cursor = self.world.get::<&Parent>(curr).ok().map(|p| p.0);
        }

        self.detach_parent(child);

        let _ = self.world.insert_one(child, Parent(new_parent));
        if let Ok(mut children) = self.world.get::<&mut Children>(new_parent) {
            if !children.0.contains(&child) {
                children.0.push(child);
            }
        } else {
            let _ = self.world.insert_one(new_parent, Children(vec![child]));
        }
        Ok(())
    }

    pub fn detach_parent(&mut self, child: hecs::Entity) {
        let old_parent = self.world.get::<&Parent>(child).ok().map(|p| p.0);
        let _ = self.world.remove_one::<Parent>(child);
        if let Some(parent) = old_parent
            && let Ok(mut children) = self.world.get::<&mut Children>(parent)
        {
            children.0.retain(|&e| e != child);
        }
    }

    /// Recursively despawns `root` and all descendants without leaking orphaned child entities.
    pub fn despawn_recursive(&mut self, root: hecs::Entity) {
        if !self.world.contains(root) {
            return;
        }
        self.detach_parent(root);

        let mut to_despawn = Vec::new();
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(e) = stack.pop() {
            if !seen.insert(e) {
                continue;
            }
            to_despawn.push(e);
            if let Ok(children) = self.world.get::<&Children>(e) {
                stack.extend(children.0.iter().copied());
            }
        }

        for e in to_despawn {
            if self.hovered_entity == Some(e) {
                self.hovered_entity = None;
            }
            let _ = self.world.despawn(e);
        }
    }

    pub fn set_hovered(&mut self, next: Option<hecs::Entity>) {
        if self.hovered_entity == next {
            return;
        }
        if let Some(prev) = self.hovered_entity
            && self.world.contains(prev)
        {
            let _ = self.world.remove_one::<HoverHighlight>(prev);
        }
        if let Some(entity) = next
            && self.world.contains(entity)
        {
            let _ = self.world.insert_one(entity, HoverHighlight::default());
            self.hovered_entity = Some(entity);
        } else {
            self.hovered_entity = None;
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let animated = step_animations(&mut self.world, dt);
        propagate_transforms(&mut self.world);
        animated
    }
}
