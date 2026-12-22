#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, PI};

use glam::{Quat, Vec3};
use triage_engine3d::assets::{MaterialHandle, MeshData, MeshHandle, MeshRenderer};
use triage_engine3d::ecs::EngineWorld;
use triage_engine3d::gltf_loader::load_glb_bytes;
use triage_engine3d::hecs::Entity;
use triage_engine3d::light::PointLight;
use triage_engine3d::material::{PbrMaterial, rgb_srgb_to_linear, rgba_srgb_to_linear};
use triage_engine3d::picking::{Aabb, PickCollider, Pickable};
use triage_engine3d::transform::LocalTransform;

const STUDIO_TOTEM_GLB: &[u8] = include_bytes!("../assets/studio_totem.glb");

use crate::scene::{
    CAFE_HIT_ID, DOOR_HIT_ID, DeskEntity, LAMP_HIT_ID, OFFICE_DOOR_POS, OfficeWorld,
    PET_CAT_HIT_ID, PET_DOG_HIT_ID, SkyPhase, ToolKind, WHITEBOARD_HIT_ID, WINDOW_HIT_ID,
    WeatherKind, WorkerMood,
};

const PRIORITY_PROP: i32 = 10;
const PRIORITY_PET: i32 = 15;
const PRIORITY_DESK: i32 = 20;
const PRIORITY_SUBAGENT: i32 = 22;
const PRIORITY_WORKER: i32 = 25;
const PRIORITY_WAITING_WORKER: i32 = 30;

const DESK_POOL_LIGHTS: usize = 3;

#[derive(Clone, Copy)]
struct SharedAssets {
    box_mesh: MeshHandle,
    cyl_mesh: MeshHandle,
    matte: MaterialHandle,
    matte_no_cast: MaterialHandle,
    satin_wood: MaterialHandle,
    satin_plastic: MaterialHandle,
    metal_brass: MaterialHandle,
    metal_dark: MaterialHandle,
    unshadowed: MaterialHandle,
}

impl SharedAssets {
    fn register(engine: &mut EngineWorld) -> Self {
        let box_mesh = engine.assets.add_mesh(MeshData::unit_box());
        let cyl_mesh = engine.assets.add_mesh(MeshData::unit_cylinder(12));

        let white = [1.0, 1.0, 1.0, 1.0];
        let matte = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.0,
            roughness: 0.84,
            ..Default::default()
        });
        let matte_no_cast = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.0,
            roughness: 0.84,
            cast_shadows: false,
            receive_shadows: true,
            ..Default::default()
        });
        let satin_wood = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.04,
            roughness: 0.50,
            ..Default::default()
        });
        let satin_plastic = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.08,
            roughness: 0.36,
            ..Default::default()
        });
        let metal_brass = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.88,
            roughness: 0.26,
            ..Default::default()
        });
        let metal_dark = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.72,
            roughness: 0.38,
            ..Default::default()
        });
        let unshadowed = engine.assets.add_material(PbrMaterial {
            base_color: white,
            metallic: 0.0,
            roughness: 0.55,
            cast_shadows: false,
            receive_shadows: false,
            ..Default::default()
        });

        Self {
            box_mesh,
            cyl_mesh,
            matte,
            matte_no_cast,
            satin_wood,
            satin_plastic,
            metal_brass,
            metal_dark,
            unshadowed,
        }
    }
}

struct WindowRig {
    root: Entity,
    top_sky: Entity,
    horizon_sky: Entity,
    orb: Entity,
    stars: Vec<Entity>,
    buildings: Vec<Entity>,
    city_lights: Vec<Entity>,
    peak: Entity,
    clouds: Vec<Entity>,
    rain: Vec<Entity>,
    window_light: Entity,
}

struct WhiteboardRig {
    root: Entity,
    stickies: Vec<Entity>,
    active_bar: Entity,
    wait_bar: Entity,
}

struct CafeRig {
    root: Entity,
    status_led: Entity,
    steam_puffs: Vec<Entity>,
    cafe_light: Entity,
}

struct LoungeRig {
    outer_rug: Entity,
    floor_lamp_root: Entity,
    floor_lamp_shade: Entity,
    floor_lamp_light: Entity,
}

struct PendantRig {
    roots: [Entity; 2],
    shades: [Entity; 2],
    bulbs: [Entity; 2],
    lights: [Entity; 2],
}

struct CharacterRig {
    root: Entity,
    all_meshes: Vec<Entity>,
    selection_ring: Entity,
    left_leg: Entity,
    left_shoe: Entity,
    right_leg: Entity,
    right_shoe: Entity,
    body_pivot: Entity,
    torso: Entity,
    left_arm: Entity,
    right_arm: Entity,
    head_pivot: Entity,
    zzz_cubes: [Entity; 3],
    scale: f32,
}

struct CatRig {
    root: Entity,
    all_meshes: Vec<Entity>,
    body_pivot: Entity,
    tail: Entity,
    hearts: [Entity; 2],
}

struct DogRig {
    root: Entity,
    all_meshes: Vec<Entity>,
    body_pivot: Entity,
    legs: [Entity; 4],
    tail: Entity,
    hearts: [Entity; 2],
}

struct MonitorRig {
    screen: Entity,
    lines: [Entity; 5],
    yaw: f32,
    base_local: Vec3,
}

struct SubagentRig {
    character: CharacterRig,
    laptop_base: Entity,
    laptop_screen: Entity,
}

struct DeskRig {
    root: Entity,
    halo_pad: Entity,
    fill_bar: Entity,
    clutter: [Entity; 4],
    monitors: Vec<MonitorRig>,
    monitor_count: u8,
    worker: CharacterRig,
    alert_diamond: Entity,
    subagents: HashMap<String, SubagentRig>,
}

pub struct OfficeSceneGraph {
    pub engine: EngineWorld,
    assets: SharedAssets,
    window: WindowRig,
    whiteboard: WhiteboardRig,
    door_hinge: Entity,
    pendants: PendantRig,
    cafe: CafeRig,
    lounge: LoungeRig,
    host: CharacterRig,
    cat: CatRig,
    dog: DogRig,
    residents: HashMap<String, CharacterRig>,
    desks: HashMap<String, DeskRig>,
    desk_lights: [Entity; DESK_POOL_LIGHTS],
    #[allow(dead_code)]
    totem_root: Option<Entity>,
    hovered_id: Option<String>,
}

impl Default for OfficeSceneGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl OfficeSceneGraph {
    pub fn new() -> Self {
        let mut engine = EngineWorld::new();
        let assets = SharedAssets::register(&mut engine);

        build_loft_shell(&mut engine, &assets);
        let window = build_skyline_window(&mut engine, &assets);
        let whiteboard = build_whiteboard(&mut engine, &assets);
        let door_hinge = build_left_wall_decor(&mut engine, &assets);
        let pendants = build_pendant_lights(&mut engine, &assets);
        let cafe = build_cafe_and_cooler(&mut engine, &assets);
        let lounge = build_lounge_area(&mut engine, &assets);

        spawn_plant(&mut engine, &assets, Vec3::new(-6.45, 0.0, -5.05), 1.05);
        spawn_plant(&mut engine, &assets, Vec3::new(6.65, 0.0, -1.55), 0.95);
        spawn_plant(&mut engine, &assets, Vec3::new(-6.45, 0.0, 4.65), 0.90);

        let host = spawn_character_rig(
            &mut engine,
            &assets,
            Vec3::new(-5.32, 0.24, 1.95),
            FRAC_PI_2,
            [0.36, 0.74, 0.68, 1.0],
            1.0,
            777,
            None,
        );

        let cat = spawn_cat_rig(&mut engine, &assets);
        let dog = spawn_dog_rig(&mut engine, &assets);

        let desk_lights = [0, 1, 2].map(|_| {
            let e = engine.spawn_empty(LocalTransform::from_xyz(0.0, 1.6, 0.0));
            let _ = engine.world.insert_one(
                e,
                PointLight {
                    color: [1.0, 0.88, 0.68],
                    intensity: 0.0,
                    range: 3.4,
                    enabled: false,
                },
            );
            e
        });

        let totem_root = load_glb_bytes(&mut engine, STUDIO_TOTEM_GLB)
            .ok()
            .map(|inst| {
                if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(inst.root) {
                    lt.translation = Vec3::new(6.15, 0.0, 1.35);
                }
                inst.root
            });

        let mut scene = Self {
            engine,
            assets,
            window,
            whiteboard,
            door_hinge,
            pendants,
            cafe,
            lounge,
            host,
            cat,
            dog,
            residents: HashMap::new(),
            desks: HashMap::new(),
            desk_lights,
            totem_root,
            hovered_id: None,
        };
        scene.sync(&OfficeWorld::default(), 0.0);
        scene
    }

    pub fn hovered_id(&self) -> Option<&str> {
        self.hovered_id.as_deref()
    }

    pub fn set_hovered_id(&mut self, id: Option<&str>) {
        let next = id.map(str::to_string);
        if self.hovered_id == next {
            return;
        }
        self.hovered_id = next;
        self.apply_hover();
    }

    fn apply_hover(&mut self) {
        let Some(id) = self.hovered_id.as_deref() else {
            self.engine.set_hovered_entities([]);
            return;
        };
        let roots: Vec<Entity> = match id {
            WHITEBOARD_HIT_ID => vec![self.whiteboard.root],
            WINDOW_HIT_ID => vec![self.window.root],
            CAFE_HIT_ID => vec![self.cafe.root],
            DOOR_HIT_ID => vec![self.door_hinge],
            LAMP_HIT_ID => vec![
                self.lounge.floor_lamp_root,
                self.pendants.roots[0],
                self.pendants.roots[1],
            ],
            PET_CAT_HIT_ID => vec![self.cat.root],
            PET_DOG_HIT_ID => vec![self.dog.root],
            session_id => {
                if let Some(rig) = self.desks.get(session_id) {
                    let mut list = vec![rig.root, rig.worker.root];
                    for sub in rig.subagents.values() {
                        list.push(sub.character.root);
                    }
                    list
                } else {
                    Vec::new()
                }
            }
        };
        self.engine.set_hovered_entities(roots);
    }

    pub fn focus_target_for_id(&self, world: &OfficeWorld, id: &str) -> Option<(Vec3, f32)> {
        match id {
            WHITEBOARD_HIT_ID => Some((Vec3::new(3.2, 2.05, -4.6), 9.5)),
            WINDOW_HIT_ID => Some((Vec3::new(-2.8, 2.05, -4.6), 9.5)),
            CAFE_HIT_ID => Some((Vec3::new(5.5, 0.95, -3.5), 9.0)),
            DOOR_HIT_ID => Some((Vec3::new(-6.6, 1.05, -2.5), 9.5)),
            LAMP_HIT_ID => Some((Vec3::new(-5.2, 1.10, 1.4), 9.5)),
            PET_CAT_HIT_ID => Some((world.cat_world_position().0 + Vec3::new(0.0, 0.4, 0.0), 8.2)),
            PET_DOG_HIT_ID => Some((
                world.dog_world_position().0 + Vec3::new(0.0, 0.45, 0.0),
                8.2,
            )),
            session_id => {
                let desk = world
                    .desks
                    .iter()
                    .find(|d| d.data.session_id == session_id)?;
                let anchor = if desk.data.mood == WorkerMood::WaitingApproval {
                    desk.current_worker_world
                } else {
                    desk.desk_world
                };
                Some((anchor + Vec3::new(0.0, 0.85, 0.0), 8.8))
            }
        }
    }

    pub fn sync(&mut self, world: &OfficeWorld, dt: f32) {
        self.update_lighting(world);
        self.update_window(world);
        self.update_whiteboard(world);
        self.update_door(world.door_open_frac);
        self.update_pendants(world.lights_on, world.sky_phase == SkyPhase::Night);
        self.update_cafe(world);
        self.update_lounge(world);
        self.update_ambient_life(world);
        self.sync_desks(world);
        if self.hovered_id.is_some() {
            self.apply_hover();
        }
        self.engine.step(dt);
    }

    fn update_lighting(&mut self, world: &OfficeWorld) {
        // Positive X/Y/Z sun front-lights the (-X, -Z) cutaway walls and casts grounded shadows across oak planks.
        let (sky_srgb, ground_srgb, amb_intensity, sun_dir, sun_intensity, sun_srgb, clear_srgb) =
            match world.sky_phase {
                SkyPhase::Dawn => (
                    [0.72, 0.62, 0.68],
                    [0.34, 0.25, 0.21],
                    0.56,
                    Vec3::new(0.38, 0.82, 0.52),
                    1.75,
                    [0.98, 0.80, 0.74],
                    [0.14, 0.13, 0.16],
                ),
                SkyPhase::Day => (
                    [0.72, 0.78, 0.86],
                    [0.38, 0.29, 0.21],
                    0.62,
                    Vec3::new(0.34, 0.88, 0.48),
                    2.15,
                    [1.0, 0.95, 0.87],
                    [0.13, 0.14, 0.16],
                ),
                SkyPhase::Sunset => (
                    [0.86, 0.62, 0.48],
                    [0.36, 0.24, 0.18],
                    0.54,
                    Vec3::new(0.44, 0.72, 0.54),
                    1.90,
                    [1.0, 0.69, 0.47],
                    [0.15, 0.11, 0.13],
                ),
                SkyPhase::Night => (
                    [0.50, 0.60, 0.78],
                    [0.28, 0.24, 0.22],
                    0.52,
                    Vec3::new(0.26, 0.85, 0.48),
                    1.35,
                    [0.76, 0.84, 0.98],
                    [0.09, 0.11, 0.14],
                ),
            };

        let light_scale = if world.lights_on { 1.0 } else { 0.52 };
        let amb_scale = if world.lights_on { 1.0 } else { 0.62 };

        let rig = &mut self.engine.lighting;
        rig.sun.direction = sun_dir.normalize();
        rig.sun.color = rgb_srgb_to_linear(sun_srgb);
        rig.sun.intensity = sun_intensity * light_scale;
        rig.sun.shadow_ortho_half = 10.5;
        rig.sun.shadow_distance = 24.0;
        rig.shadow_focus = Vec3::new(0.0, 0.8, -0.2);

        rig.ambient.sky_color = rgb_srgb_to_linear(sky_srgb);
        rig.ambient.ground_color = rgb_srgb_to_linear(ground_srgb);
        rig.ambient.intensity = amb_intensity * amb_scale;
        rig.clear_color = rgb_srgb_to_linear(clear_srgb);
    }

    fn update_window(&mut self, world: &OfficeWorld) {
        let (mut top_sky, mut horizon_sky, orb_color, city_lit, win_light_col, win_light_int) =
            match world.sky_phase {
                SkyPhase::Dawn => (
                    [0.48, 0.42, 0.62, 1.0],
                    [0.95, 0.66, 0.56, 1.0],
                    [1.0, 0.80, 0.55, 1.0],
                    0.45,
                    [0.96, 0.70, 0.60],
                    0.95,
                ),
                SkyPhase::Day => (
                    [0.38, 0.68, 0.94, 1.0],
                    [0.68, 0.86, 0.98, 1.0],
                    [1.0, 0.95, 0.72, 1.0],
                    0.0,
                    [0.72, 0.86, 1.0],
                    0.85,
                ),
                SkyPhase::Sunset => (
                    [0.42, 0.30, 0.54, 1.0],
                    [0.96, 0.52, 0.36, 1.0],
                    [1.0, 0.56, 0.32, 1.0],
                    0.75,
                    [1.0, 0.58, 0.38],
                    1.05,
                ),
                SkyPhase::Night => (
                    [0.08, 0.12, 0.24, 1.0],
                    [0.14, 0.20, 0.36, 1.0],
                    [0.92, 0.94, 0.84, 1.0],
                    0.95,
                    [0.36, 0.50, 0.84],
                    0.65,
                ),
            };

        if world.weather == WeatherKind::Rain {
            top_sky = [top_sky[0] * 0.55, top_sky[1] * 0.58, top_sky[2] * 0.65, 1.0];
            horizon_sky = [
                horizon_sky[0] * 0.60,
                horizon_sky[1] * 0.64,
                horizon_sky[2] * 0.70,
                1.0,
            ];
        } else if world.weather == WeatherKind::Clouds {
            top_sky = [
                top_sky[0] * 0.82 + 0.12,
                top_sky[1] * 0.82 + 0.12,
                top_sky[2] * 0.84 + 0.12,
                1.0,
            ];
        }

        set_color_emissive(&mut self.engine, self.window.top_sky, top_sky, 0.55);
        set_color_emissive(&mut self.engine, self.window.horizon_sky, horizon_sky, 0.58);

        if let Ok(mut pl) = self
            .engine
            .world
            .get::<&mut PointLight>(self.window.window_light)
        {
            pl.color = rgb_srgb_to_linear(win_light_col);
            pl.intensity = win_light_int;
        }

        let show_orb = world.weather != WeatherKind::Rain;
        set_visible(&mut self.engine, self.window.orb, show_orb);
        if show_orb {
            set_color_emissive(&mut self.engine, self.window.orb, orb_color, 0.92);
        }

        let is_night = world.sky_phase == SkyPhase::Night;
        for (i, &star) in self.window.stars.iter().enumerate() {
            set_visible(&mut self.engine, star, is_night);
            if is_night {
                let twinkle = 0.5 + 0.5 * (world.elapsed * 2.4 + i as f32).sin();
                set_emissive(
                    &mut self.engine,
                    star,
                    [0.95, 0.96, 1.0, 1.0],
                    0.55 + twinkle * 0.4,
                );
            }
        }

        let silhouette = if is_night {
            [0.10, 0.13, 0.20, 1.0]
        } else {
            [0.24, 0.30, 0.38, 1.0]
        };
        for &b in &self.window.buildings {
            set_color_emissive(&mut self.engine, b, silhouette, 0.05);
        }
        set_color_emissive(&mut self.engine, self.window.peak, silhouette, 0.05);

        let lit_visible = city_lit > 0.1;
        for &win_sq in &self.window.city_lights {
            set_visible(&mut self.engine, win_sq, lit_visible);
            if lit_visible {
                set_emissive(&mut self.engine, win_sq, [1.0, 0.86, 0.48, 1.0], city_lit);
            }
        }

        let cloud_color = if world.weather == WeatherKind::Rain {
            [0.48, 0.54, 0.62, 1.0]
        } else {
            [0.96, 0.96, 0.98, 1.0]
        };
        let cloud_count = match world.weather {
            WeatherKind::Clear => 2,
            WeatherKind::Clouds | WeatherKind::Rain => 4,
        };
        for (ci, &cloud) in self.window.clouds.iter().enumerate() {
            let vis = ci < cloud_count;
            set_visible(&mut self.engine, cloud, vis);
            if vis {
                let span = 4.2_f32;
                let offset = ((world.elapsed * 0.28 + ci as f32 * 1.15) % span) - span * 0.5;
                let cx = (-2.8 + offset).clamp(-4.8, -0.8);
                let cy = 2.68 + ((ci % 2) as f32) * 0.24;
                if let Ok(mut lt) = self.engine.world.get::<&mut LocalTransform>(cloud) {
                    lt.translation = Vec3::new(cx, cy, -5.242 + (ci as f32) * 0.004);
                }
                set_color_emissive(&mut self.engine, cloud, cloud_color, 0.32);
            }
        }

        let is_rain = world.weather == WeatherKind::Rain;
        for (ri, &drop_e) in self.window.rain.iter().enumerate() {
            set_visible(&mut self.engine, drop_e, is_rain);
            if is_rain {
                let rx = -4.95 + (ri as f32) * 0.33;
                let cycle = (world.elapsed * 3.4 + ri as f32 * 0.37).fract();
                let ry = 2.95 - cycle * 1.35;
                if let Ok(mut lt) = self.engine.world.get::<&mut LocalTransform>(drop_e) {
                    lt.translation = Vec3::new(rx, ry, -5.214);
                }
            }
        }
    }

    fn update_whiteboard(&mut self, world: &OfficeWorld) {
        let sticky_count = 3 + world.desks.len().min(6);
        for (i, &sticky) in self.whiteboard.stickies.iter().enumerate() {
            set_visible(&mut self.engine, sticky, i < sticky_count);
        }

        let active_h = (0.14 + world.active_agents.min(5) as f32 * 0.10).min(0.62);
        if let Ok(mut lt) = self
            .engine
            .world
            .get::<&mut LocalTransform>(self.whiteboard.active_bar)
        {
            lt.translation.y = 1.72 + active_h * 0.5;
            lt.scale.y = active_h;
        }

        let wait_h = (0.08 + world.waiting_approvals.min(5) as f32 * 0.11).min(0.62);
        if let Ok(mut lt) = self
            .engine
            .world
            .get::<&mut LocalTransform>(self.whiteboard.wait_bar)
        {
            lt.translation.y = 1.72 + wait_h * 0.5;
            lt.scale.y = wait_h;
        }
        let (wait_col, wait_em) = if world.waiting_approvals > 0 {
            ([1.0, 0.76, 0.30, 1.0], 0.55)
        } else {
            ([0.64, 0.68, 0.70, 1.0], 0.10)
        };
        set_color_emissive(
            &mut self.engine,
            self.whiteboard.wait_bar,
            wait_col,
            wait_em,
        );
    }

    fn update_door(&mut self, door_open_frac: f32) {
        let door_yaw = door_open_frac.clamp(0.0, 1.0) * 1.18;
        if let Ok(mut lt) = self
            .engine
            .world
            .get::<&mut LocalTransform>(self.door_hinge)
        {
            lt.rotation = Quat::from_rotation_y(door_yaw);
        }
    }

    fn update_pendants(&mut self, lights_on: bool, is_night: bool) {
        let shade_em = if lights_on { 0.05 } else { 0.0 };
        let (bulb_col, bulb_em) = if lights_on {
            ([1.0, 0.92, 0.72, 1.0], 0.95)
        } else {
            ([0.42, 0.39, 0.34, 1.0], 0.05)
        };
        for i in 0..2 {
            set_emissive(
                &mut self.engine,
                self.pendants.shades[i],
                [0.84, 0.66, 0.38, 1.0],
                shade_em,
            );
            set_color_emissive(&mut self.engine, self.pendants.bulbs[i], bulb_col, bulb_em);
            if let Ok(mut pl) = self
                .engine
                .world
                .get::<&mut PointLight>(self.pendants.lights[i])
            {
                pl.enabled = lights_on;
                pl.intensity = if !lights_on {
                    0.0
                } else if is_night {
                    2.20
                } else {
                    1.50
                };
            }
        }
    }

    fn update_cafe(&mut self, world: &OfficeWorld) {
        let cafe_pos = Vec3::new(5.5, 0.0, -3.5);
        let is_brewing = world.cafe_brew_remaining > 0.0;
        let (led_col, led_em) = if is_brewing {
            ([0.46, 0.96, 0.62, 1.0], 1.0)
        } else {
            ([0.37, 0.83, 0.55, 1.0], 0.8)
        };
        set_color_emissive(&mut self.engine, self.cafe.status_led, led_col, led_em);

        if let Ok(mut pl) = self
            .engine
            .world
            .get::<&mut PointLight>(self.cafe.cafe_light)
        {
            pl.enabled = world.lights_on || is_brewing;
            pl.intensity = if is_brewing {
                1.45
            } else if world.lights_on {
                0.95
            } else {
                0.22
            };
        }

        let steam_count = if is_brewing { 6 } else { 3 };
        let steam_speed = if is_brewing { 1.65 } else { 0.9 };
        for (si, &puff) in self.cafe.steam_puffs.iter().enumerate() {
            let vis = si < steam_count;
            set_visible(&mut self.engine, puff, vis);
            if vis {
                let phase =
                    (world.elapsed * steam_speed + si as f32 * (1.0 / steam_count as f32)).fract();
                let sy = 1.16 + phase * if is_brewing { 0.72 } else { 0.48 };
                let sx = 0.18
                    + (world.elapsed * 2.8 + si as f32).sin()
                        * if is_brewing { 0.08 } else { 0.05 };
                let puff_scale = if is_brewing { 0.055 } else { 0.04 };
                let diam = 2.0 * puff_scale * (1.0 - phase * 0.55);
                if let Ok(mut lt) = self.engine.world.get::<&mut LocalTransform>(puff) {
                    lt.translation = cafe_pos + Vec3::new(sx, sy, 0.12);
                    lt.scale = Vec3::splat(diam);
                }
                set_emissive(
                    &mut self.engine,
                    puff,
                    [0.95, 0.95, 0.96, 1.0],
                    if is_brewing { 0.65 } else { 0.35 },
                );
            }
        }
    }

    fn update_lounge(&mut self, world: &OfficeWorld) {
        let is_waiting = world.waiting_approvals > 0;
        let (rug_col, rug_em) = if is_waiting {
            ([0.74, 0.56, 0.34, 1.0], 0.14)
        } else {
            ([0.68, 0.38, 0.28, 1.0], 0.0)
        };
        set_color_emissive(&mut self.engine, self.lounge.outer_rug, rug_col, rug_em);

        let (shade_col, shade_em) = if world.lights_on {
            ([1.0, 0.88, 0.60, 1.0], 0.72)
        } else {
            ([0.54, 0.46, 0.34, 1.0], 0.06)
        };
        set_color_emissive(
            &mut self.engine,
            self.lounge.floor_lamp_shade,
            shade_col,
            shade_em,
        );

        let lounge_intensity = if !world.lights_on {
            if is_waiting { 0.65 } else { 0.16 }
        } else if is_waiting {
            2.15
        } else {
            1.10
        };
        if let Ok(mut pl) = self
            .engine
            .world
            .get::<&mut PointLight>(self.lounge.floor_lamp_light)
        {
            pl.intensity = lounge_intensity;
            pl.enabled = lounge_intensity > 0.01;
        }

        update_character_pose(
            &mut self.engine,
            &self.host,
            Vec3::new(-5.32, 0.24, 1.95),
            FRAC_PI_2,
            [0.36, 0.74, 0.68, 1.0],
            WorkerMood::Completed,
            0.0,
            false,
            false,
        );
    }

    fn update_ambient_life(&mut self, world: &OfficeWorld) {
        let show = world.show_ambient_life;
        set_pick_enabled(&mut self.engine, self.cat.root, show);
        set_pick_enabled(&mut self.engine, self.dog.root, show);
        for &e in &self.cat.all_meshes {
            set_visible(&mut self.engine, e, show);
        }
        for &e in &self.dog.all_meshes {
            set_visible(&mut self.engine, e, show);
        }

        if show {
            let (cat_pos, cat_yaw) = world.cat_world_position();
            update_cat_pose(
                &mut self.engine,
                &self.cat,
                cat_pos,
                cat_yaw,
                world.elapsed,
                world.cat_happy_remaining,
            );
            let (dog_pos, dog_yaw) = world.dog_world_position();
            update_dog_pose(
                &mut self.engine,
                &self.dog,
                dog_pos,
                dog_yaw,
                world.elapsed,
                world.dog_happy_remaining,
            );
        }

        let active_res_ids: HashSet<&str> =
            world.residents.iter().map(|r| r.data.id.as_str()).collect();
        let stale_res: Vec<String> = self
            .residents
            .keys()
            .filter(|id| !active_res_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in stale_res {
            if let Some(rig) = self.residents.remove(&id) {
                self.engine.despawn_recursive(rig.root);
            }
        }

        for (i, res) in world.residents.iter().enumerate() {
            let shirt = rgba_from_u32(res.data.color);
            let rig = self
                .residents
                .entry(res.data.id.clone())
                .or_insert_with(|| {
                    spawn_character_rig(
                        &mut self.engine,
                        &self.assets,
                        res.current_world,
                        res.facing_yaw,
                        shirt,
                        0.88,
                        hash_str(&res.data.id),
                        None,
                    )
                });
            for &e in &rig.all_meshes {
                set_visible(&mut self.engine, e, show);
            }
            if show {
                update_character_pose(
                    &mut self.engine,
                    rig,
                    res.current_world,
                    res.facing_yaw,
                    shirt,
                    WorkerMood::Completed,
                    world.elapsed + i as f32 * 1.3,
                    res.is_walking,
                    false,
                );
            } else {
                for &z in &rig.zzz_cubes {
                    set_visible(&mut self.engine, z, false);
                }
            }
        }
    }

    fn sync_desks(&mut self, world: &OfficeWorld) {
        let active_ids: HashSet<&str> = world
            .desks
            .iter()
            .map(|d| d.data.session_id.as_str())
            .collect();
        let stale_ids: Vec<String> = self
            .desks
            .keys()
            .filter(|id| !active_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in stale_ids {
            if let Some(rig) = self.desks.remove(&id) {
                despawn_desk_rig(&mut self.engine, rig);
            }
        }

        for (desk_index, desk) in world.desks.iter().enumerate() {
            let needs_rebuild = self
                .desks
                .get(&desk.data.session_id)
                .is_some_and(|existing| existing.monitor_count != desk.data.monitor_count);
            if needs_rebuild && let Some(old) = self.desks.remove(&desk.data.session_id) {
                despawn_desk_rig(&mut self.engine, old);
            }

            let rig = self
                .desks
                .entry(desk.data.session_id.clone())
                .or_insert_with(|| spawn_desk_rig(&mut self.engine, &self.assets, desk));

            update_desk_rig(
                &mut self.engine,
                &self.assets,
                rig,
                desk,
                desk_index,
                world.elapsed,
            );
        }

        // Pool up to 3 desk PointLights over selected or waiting desks.
        let mut highlighted_desks: Vec<&DeskEntity> = world.desks.iter().collect();
        highlighted_desks.sort_by_key(|d| {
            let wait_rank = i32::from(d.data.mood != WorkerMood::WaitingApproval);
            let sel_rank = i32::from(!d.data.is_selected);
            (wait_rank, sel_rank)
        });
        for (slot, &light_entity) in self.desk_lights.iter().enumerate() {
            if let Some(desk) = highlighted_desks.get(slot) {
                if let Ok(mut lt) = self.engine.world.get::<&mut LocalTransform>(light_entity) {
                    lt.translation = desk.desk_world + Vec3::new(-0.3, 1.35, 0.0);
                }
                let col = tool_screen_color(desk.data.tool_kind, desk.data.mood);
                if let Ok(mut pl) = self.engine.world.get::<&mut PointLight>(light_entity) {
                    pl.color = rgb_srgb_to_linear([col[0], col[1], col[2]]);
                    pl.intensity = if desk.data.mood == WorkerMood::Napping {
                        0.25
                    } else if desk.data.mood == WorkerMood::WaitingApproval || desk.data.is_selected
                    {
                        1.05
                    } else {
                        0.55
                    };
                    pl.enabled = true;
                }
            } else if let Ok(mut pl) = self.engine.world.get::<&mut PointLight>(light_entity) {
                pl.enabled = false;
                pl.intensity = 0.0;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_box_raw(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    mat: MaterialHandle,
    center: Vec3,
    half_extents: Vec3,
    yaw: f32,
    srgb_rgba: [f32; 4],
    emissive: f32,
) -> Entity {
    let mut renderer =
        MeshRenderer::new(assets.box_mesh, mat).with_tint(rgba_srgb_to_linear(srgb_rgba));
    if emissive > 0.0 {
        let lin = rgb_srgb_to_linear([srgb_rgba[0], srgb_rgba[1], srgb_rgba[2]]);
        renderer.emissive_add = [lin[0] * emissive, lin[1] * emissive, lin[2] * emissive];
    }
    engine.spawn_mesh_with(
        LocalTransform::from_trs(center, Quat::from_rotation_y(yaw), half_extents * 2.0),
        renderer,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_child_box(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    parent: Entity,
    mat: MaterialHandle,
    local_pos: Vec3,
    half_extents: Vec3,
    yaw: f32,
    srgb_rgba: [f32; 4],
    emissive: f32,
) -> Entity {
    let e = spawn_box_raw(
        engine,
        assets,
        mat,
        local_pos,
        half_extents,
        yaw,
        srgb_rgba,
        emissive,
    );
    let _ = engine.set_parent(e, parent);
    e
}

#[allow(clippy::too_many_arguments)]
fn spawn_cyl_raw(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    mat: MaterialHandle,
    center: Vec3,
    radius: f32,
    height: f32,
    srgb_rgba: [f32; 4],
    emissive: f32,
) -> Entity {
    let mut renderer =
        MeshRenderer::new(assets.cyl_mesh, mat).with_tint(rgba_srgb_to_linear(srgb_rgba));
    if emissive > 0.0 {
        let lin = rgb_srgb_to_linear([srgb_rgba[0], srgb_rgba[1], srgb_rgba[2]]);
        renderer.emissive_add = [lin[0] * emissive, lin[1] * emissive, lin[2] * emissive];
    }
    engine.spawn_mesh_with(
        LocalTransform::from_trs(
            center,
            Quat::IDENTITY,
            Vec3::new(radius * 2.0, height, radius * 2.0),
        ),
        renderer,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_child_cyl(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    parent: Entity,
    mat: MaterialHandle,
    local_pos: Vec3,
    radius: f32,
    height: f32,
    srgb_rgba: [f32; 4],
    emissive: f32,
) -> Entity {
    let e = spawn_cyl_raw(
        engine, assets, mat, local_pos, radius, height, srgb_rgba, emissive,
    );
    let _ = engine.set_parent(e, parent);
    e
}

fn spawn_prop_collider(
    engine: &mut EngineWorld,
    parent: Option<Entity>,
    center: Vec3,
    half_extents: Vec3,
    id: &str,
    priority: i32,
) -> Entity {
    let e = engine.spawn_empty(LocalTransform::from_translation(center));
    let _ = engine.world.insert(
        e,
        (
            Pickable::new(id),
            PickCollider::new(Aabb::from_half_extents(half_extents), priority),
        ),
    );
    if let Some(p) = parent {
        let _ = engine.set_parent(e, p);
    }
    e
}

fn set_visible(engine: &mut EngineWorld, entity: Entity, visible: bool) {
    if let Ok(mut mr) = engine.world.get::<&mut MeshRenderer>(entity) {
        mr.visible = visible;
    }
}

fn set_pick_enabled(engine: &mut EngineWorld, entity: Entity, enabled: bool) {
    if let Ok(mut pc) = engine.world.get::<&mut PickCollider>(entity) {
        pc.enabled = enabled;
    }
}

fn set_color_emissive(
    engine: &mut EngineWorld,
    entity: Entity,
    srgb_rgba: [f32; 4],
    emissive: f32,
) {
    if let Ok(mut mr) = engine.world.get::<&mut MeshRenderer>(entity) {
        let lin = rgba_srgb_to_linear(srgb_rgba);
        mr.color_tint = lin;
        mr.emissive_add = [lin[0] * emissive, lin[1] * emissive, lin[2] * emissive];
    }
}

fn set_emissive(engine: &mut EngineWorld, entity: Entity, srgb_rgba: [f32; 4], emissive: f32) {
    if let Ok(mut mr) = engine.world.get::<&mut MeshRenderer>(entity) {
        let lin = rgb_srgb_to_linear([srgb_rgba[0], srgb_rgba[1], srgb_rgba[2]]);
        mr.emissive_add = [lin[0] * emissive, lin[1] * emissive, lin[2] * emissive];
    }
}

fn build_loft_shell(engine: &mut EngineWorld, assets: &SharedAssets) {
    // Subfloor slab & walnut border trim.
    spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(0.0, -0.16, 0.2),
        Vec3::new(7.45, 0.16, 5.65),
        0.0,
        [0.24, 0.16, 0.11, 1.0],
        0.0,
    );

    // Alternating warm hardwood planks.
    let plank_palette = [
        [0.58, 0.41, 0.27, 1.0],
        [0.53, 0.37, 0.24, 1.0],
        [0.62, 0.45, 0.30, 1.0],
        [0.49, 0.34, 0.22, 1.0],
    ];
    let rows = 14_usize;
    let total_x = 14.5_f32;
    let row_depth = 10.95_f32 / rows as f32;
    for r in 0..rows {
        let z = -5.25 + (r as f32 + 0.5) * row_depth;
        let stagger = ((r % 3) as f32) * 1.1;
        let cols = 5_usize;
        let seg_w = total_x / cols as f32;
        for c in 0..cols {
            let raw_x0 = -7.25 + c as f32 * seg_w + (if c > 0 { stagger * 0.22 } else { 0.0 });
            let raw_x1 = (-7.25 + (c + 1) as f32 * seg_w + stagger * 0.22).min(7.25);
            if raw_x1 - raw_x0 <= 0.15 {
                continue;
            }
            let cx = (raw_x0 + raw_x1) * 0.5;
            let hw = (raw_x1 - raw_x0) * 0.5 - 0.014;
            let color = plank_palette[(r * 3 + c) % plank_palette.len()];
            spawn_box_raw(
                engine,
                assets,
                assets.matte_no_cast,
                Vec3::new(cx, 0.002, z),
                Vec3::new(hw, 0.003, row_depth * 0.5 - 0.012),
                0.0,
                color,
                0.0,
            );
        }
    }

    // Cutaway back wall (-Z) and left wall (-X): cream plaster upper + wood wainscoting lower.
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(0.0, 1.95, -5.52),
        Vec3::new(7.58, 2.02, 0.16),
        0.0,
        [0.86, 0.82, 0.75, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-7.42, 1.95, 0.2),
        Vec3::new(0.16, 2.02, 5.88),
        0.0,
        [0.81, 0.77, 0.70, 1.0],
        0.0,
    );

    // Lower wainscoting panels + dado rails + oak baseboards.
    spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(0.0, 0.52, -5.34),
        Vec3::new(7.36, 0.50, 0.025),
        0.0,
        [0.72, 0.69, 0.63, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(0.0, 1.03, -5.32),
        Vec3::new(7.38, 0.035, 0.04),
        0.0,
        [0.45, 0.32, 0.22, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(0.0, 0.09, -5.32),
        Vec3::new(7.38, 0.09, 0.038),
        0.0,
        [0.36, 0.25, 0.17, 1.0],
        0.0,
    );

    spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(-7.24, 0.52, 0.2),
        Vec3::new(0.025, 0.50, 5.56),
        0.0,
        [0.68, 0.65, 0.59, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(-7.22, 1.03, 0.2),
        Vec3::new(0.04, 0.035, 5.58),
        0.0,
        [0.45, 0.32, 0.22, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(-7.22, 0.09, 0.2),
        Vec3::new(0.038, 0.09, 5.58),
        0.0,
        [0.36, 0.25, 0.17, 1.0],
        0.0,
    );
}

fn build_skyline_window(engine: &mut EngineWorld, assets: &SharedAssets) -> WindowRig {
    let win_c = Vec3::new(-2.8, 2.38, -5.29);
    let oak = [0.42, 0.29, 0.20, 1.0];
    let root = engine.spawn_empty(LocalTransform::default());

    spawn_prop_collider(
        engine,
        None,
        Vec3::new(win_c.x, win_c.y, -5.22),
        Vec3::new(2.75, 1.05, 0.25),
        WINDOW_HIT_ID,
        PRIORITY_PROP,
    );

    let top_bar = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(win_c.x, 3.34, win_c.z),
        Vec3::new(2.68, 0.07, 0.06),
        0.0,
        oak,
        0.0,
    );
    let _ = engine.set_parent(top_bar, root);
    for sx in [-5.41_f32, -0.19] {
        let side = spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(sx, 2.345, win_c.z),
            Vec3::new(0.07, 0.92, 0.06),
            0.0,
            oak,
            0.0,
        );
        let _ = engine.set_parent(side, root);
    }
    let sill = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(win_c.x, 1.37, -5.20),
        Vec3::new(2.74, 0.045, 0.14),
        0.0,
        [0.52, 0.36, 0.25, 1.0],
        0.0,
    );
    let _ = engine.set_parent(sill, root);

    for sx in [-4.75_f32, -1.05] {
        spawn_cyl_raw(
            engine,
            assets,
            assets.matte,
            Vec3::new(sx, 1.48, -5.20),
            0.09,
            0.13,
            [0.72, 0.41, 0.28, 1.0],
            0.0,
        );
        spawn_box_raw(
            engine,
            assets,
            assets.matte,
            Vec3::new(sx, 1.59, -5.20),
            Vec3::new(0.075, 0.075, 0.075),
            0.0,
            [0.30, 0.64, 0.42, 1.0],
            0.0,
        );
    }

    let top_sky = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(win_c.x, 2.81, -5.330),
        Vec3::new(2.53, 0.46, 0.008),
        0.0,
        [0.38, 0.68, 0.94, 1.0],
        0.55,
    );
    let horizon_sky = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(win_c.x, 1.885, -5.330),
        Vec3::new(2.53, 0.465, 0.008),
        0.0,
        [0.68, 0.86, 0.98, 1.0],
        0.58,
    );

    let orb = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(-4.35, 2.86, -5.302),
        Vec3::new(0.18, 0.18, 0.006),
        0.0,
        [1.0, 0.95, 0.72, 1.0],
        0.92,
    );

    let stars = [
        (-4.95_f32, 3.05_f32),
        (-3.4, 3.12),
        (-2.1, 2.95),
        (-0.85, 3.08),
        (-1.4, 2.72),
    ]
    .into_iter()
    .map(|(sx, sy)| {
        spawn_box_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(sx, sy, -5.302),
            Vec3::new(0.03, 0.03, 0.006),
            0.0,
            [0.95, 0.96, 1.0, 1.0],
            0.7,
        )
    })
    .collect();

    // Golden Gate bridge towers + span.
    let bridge_red = [0.76, 0.25, 0.19, 1.0];
    for &(bx, by, hx, hy, hz) in &[
        (-4.48_f32, 1.88_f32, 0.04_f32, 0.36_f32, 0.006_f32),
        (-3.82, 1.88, 0.04, 0.36, 0.006),
        (-4.15, 1.72, 0.88, 0.025, 0.005),
    ] {
        spawn_box_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(bx, by, -5.280),
            Vec3::new(hx, hy, hz),
            0.0,
            bridge_red,
            0.15,
        );
    }

    let mut buildings = Vec::new();
    let mut city_lights = Vec::new();
    for &(bx, bw, bh) in &[
        (-3.05_f32, 0.18_f32, 0.48_f32),
        (-2.62, 0.16, 0.72),
        (-2.15, 0.20, 0.88),
        (-1.68, 0.18, 0.56),
        (-1.22, 0.22, 0.64),
        (-0.74, 0.20, 0.44),
    ] {
        let base_y = 1.48 + bh * 0.5;
        buildings.push(spawn_box_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(bx, base_y, -5.280),
            Vec3::new(bw, bh * 0.5, 0.006),
            0.0,
            [0.24, 0.30, 0.38, 1.0],
            0.05,
        ));
        city_lights.push(spawn_box_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(bx - bw * 0.35, base_y + 0.05, -5.260),
            Vec3::new(0.035, 0.035, 0.005),
            0.0,
            [1.0, 0.86, 0.48, 1.0],
            0.8,
        ));
        city_lights.push(spawn_box_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(bx + bw * 0.30, base_y - 0.08, -5.260),
            Vec3::new(0.035, 0.035, 0.005),
            0.0,
            [1.0, 0.86, 0.48, 1.0],
            0.8,
        ));
    }
    let peak = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(-2.62, 2.31, -5.280),
        Vec3::new(0.08, 0.11, 0.006),
        0.0,
        [0.24, 0.30, 0.38, 1.0],
        0.05,
    );

    let clouds = (0..4)
        .map(|ci| {
            spawn_box_raw(
                engine,
                assets,
                assets.unshadowed,
                Vec3::new(win_c.x, 2.68, -5.242 + (ci as f32) * 0.004),
                Vec3::new(0.32, 0.09, 0.0015),
                0.0,
                [0.96, 0.96, 0.98, 1.0],
                0.32,
            )
        })
        .collect();

    let rain = (0..14)
        .map(|ri| {
            spawn_box_raw(
                engine,
                assets,
                assets.unshadowed,
                Vec3::new(-4.95 + (ri as f32) * 0.33, 2.2, -5.214),
                Vec3::new(0.014, 0.11, 0.004),
                0.0,
                [0.72, 0.86, 0.98, 1.0],
                0.55,
            )
        })
        .collect();

    for mx in [-3.65_f32, -1.95] {
        let m = spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(mx, 2.345, -5.184),
            Vec3::new(0.04, 0.92, 0.012),
            0.0,
            oak,
            0.0,
        );
        let _ = engine.set_parent(m, root);
    }

    let window_light = engine.spawn_empty(LocalTransform::from_xyz(-2.8, 2.25, -4.3));
    let _ = engine.world.insert_one(
        window_light,
        PointLight {
            color: rgb_srgb_to_linear([0.72, 0.86, 1.0]),
            intensity: 0.85,
            range: 7.5,
            enabled: true,
        },
    );

    WindowRig {
        root,
        top_sky,
        horizon_sky,
        orb,
        stars,
        buildings,
        city_lights,
        peak,
        clouds,
        rain,
        window_light,
    }
}

fn build_whiteboard(engine: &mut EngineWorld, assets: &SharedAssets) -> WhiteboardRig {
    let wb = Vec3::new(3.2, 2.34, -5.28);
    let oak = [0.45, 0.31, 0.21, 1.0];
    let root = engine.spawn_empty(LocalTransform::default());

    spawn_prop_collider(
        engine,
        None,
        Vec3::new(wb.x, wb.y, -5.22),
        Vec3::new(2.60, 1.02, 0.25),
        WHITEBOARD_HIT_ID,
        PRIORITY_PROP,
    );

    let top_bar = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(wb.x, 3.30, wb.z),
        Vec3::new(2.56, 0.06, 0.055),
        0.0,
        oak,
        0.0,
    );
    let bot_bar = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(wb.x, 1.38, wb.z),
        Vec3::new(2.56, 0.06, 0.055),
        0.0,
        oak,
        0.0,
    );
    let _ = engine.set_parent(top_bar, root);
    let _ = engine.set_parent(bot_bar, root);
    for sx in [0.70_f32, 5.70] {
        let side = spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(sx, wb.y, wb.z),
            Vec3::new(0.06, 0.89, 0.055),
            0.0,
            oak,
            0.0,
        );
        let _ = engine.set_parent(side, root);
    }
    let board = spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(wb.x, wb.y, -5.31),
        Vec3::new(2.43, 0.89, 0.025),
        0.0,
        [0.94, 0.92, 0.88, 1.0],
        0.10,
    );
    let _ = engine.set_parent(board, root);

    // Marker tray + markers.
    let tray = spawn_box_raw(
        engine,
        assets,
        assets.metal_dark,
        Vec3::new(wb.x, 1.36, -5.18),
        Vec3::new(1.5, 0.035, 0.045),
        0.0,
        [0.54, 0.58, 0.60, 1.0],
        0.0,
    );
    let _ = engine.set_parent(tray, root);
    for (idx, color) in [
        [0.20, 0.56, 0.82, 1.0],
        [0.86, 0.32, 0.30, 1.0],
        [0.24, 0.70, 0.44, 1.0],
    ]
    .iter()
    .enumerate()
    {
        spawn_box_raw(
            engine,
            assets,
            assets.satin_plastic,
            Vec3::new(2.4 + idx as f32 * 0.28, 1.415, -5.18),
            Vec3::new(0.08, 0.015, 0.018),
            0.0,
            *color,
            0.0,
        );
    }

    let sticky_palette = [
        [1.0, 0.84, 0.38, 1.0],
        [0.56, 0.85, 0.78, 1.0],
        [0.46, 0.84, 0.58, 1.0],
        [0.98, 0.64, 0.62, 1.0],
        [0.64, 0.78, 1.0, 1.0],
    ];
    let stickies = (0..9)
        .map(|i| {
            let sx = 1.20 + (i % 5) as f32 * 0.36;
            let sy = 2.68 - (i / 5) as f32 * 0.34;
            spawn_box_raw(
                engine,
                assets,
                assets.matte_no_cast,
                Vec3::new(sx, sy, -5.258),
                Vec3::new(0.13, 0.12, 0.012),
                0.0,
                sticky_palette[i % sticky_palette.len()],
                0.12,
            )
        })
        .collect();

    let active_bar = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(4.15, 1.80, -5.258),
        Vec3::new(0.14, 0.07, 0.012),
        0.0,
        [0.26, 0.74, 0.66, 1.0],
        0.35,
    );
    let wait_bar = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        Vec3::new(4.62, 1.76, -5.258),
        Vec3::new(0.14, 0.04, 0.012),
        0.0,
        [0.64, 0.68, 0.70, 1.0],
        0.10,
    );

    WhiteboardRig {
        root,
        stickies,
        active_bar,
        wait_bar,
    }
}

fn build_left_wall_decor(engine: &mut EngineWorld, assets: &SharedAssets) -> Entity {
    let trim_color = [0.36, 0.24, 0.16, 1.0];
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(-7.19, 2.24, -2.5),
        Vec3::new(0.06, 0.06, 0.62),
        0.0,
        trim_color,
        0.0,
    );
    for dz in [-3.06_f32, -1.94] {
        spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(-7.19, 1.09, dz),
            Vec3::new(0.06, 1.09, 0.06),
            0.0,
            trim_color,
            0.0,
        );
    }

    // Articulated door hinge on the left wall: child geometry pivots naturally when opened.
    let door_hinge = engine.spawn_empty(LocalTransform::from_translation(Vec3::new(
        -7.162, 0.0, -3.00,
    )));
    spawn_child_box(
        engine,
        assets,
        door_hinge,
        assets.satin_wood,
        Vec3::new(0.0, 1.09, 0.50),
        Vec3::new(0.015, 1.09, 0.50),
        0.0,
        [0.54, 0.36, 0.23, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        door_hinge,
        assets.satin_plastic,
        Vec3::new(0.029, 1.56, 0.50),
        Vec3::new(0.010, 0.30, 0.22),
        0.0,
        [0.64, 0.80, 0.86, 1.0],
        0.28,
    );
    spawn_child_box(
        engine,
        assets,
        door_hinge,
        assets.metal_brass,
        Vec3::new(0.057, 1.02, 0.88),
        Vec3::new(0.015, 0.03, 0.08),
        0.0,
        [0.88, 0.74, 0.38, 1.0],
        0.0,
    );
    spawn_prop_collider(
        engine,
        Some(door_hinge),
        Vec3::new(0.0, 1.12, 0.50),
        Vec3::new(0.24, 1.15, 0.56),
        DOOR_HIT_ID,
        PRIORITY_PROP,
    );

    spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(-6.78, 0.012, -2.5),
        Vec3::new(0.38, 0.004, 0.58),
        0.0,
        [0.72, 0.38, 0.25, 1.0],
        0.0,
    );

    // Tall bookshelf stocked with books (-7.06, 0, -4.15).
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(-7.06, 1.05, -4.15),
        Vec3::new(0.18, 1.05, 0.62),
        0.0,
        [0.44, 0.30, 0.20, 1.0],
        0.0,
    );
    let book_colors = [
        [0.88, 0.42, 0.32, 1.0],
        [0.34, 0.66, 0.78, 1.0],
        [0.94, 0.76, 0.34, 1.0],
        [0.44, 0.74, 0.48, 1.0],
        [0.74, 0.56, 0.88, 1.0],
    ];
    for shelf_y in [0.48_f32, 1.02, 1.56] {
        spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(-6.92, shelf_y - 0.14, -4.15),
            Vec3::new(0.22, 0.03, 0.58),
            0.0,
            [0.56, 0.39, 0.26, 1.0],
            0.0,
        );
        for bi in 0..5 {
            spawn_box_raw(
                engine,
                assets,
                assets.matte,
                Vec3::new(-6.82, shelf_y, -4.55 + bi as f32 * 0.19),
                Vec3::new(0.11, 0.13 + ((bi % 2) as f32) * 0.03, 0.045),
                0.0,
                book_colors[(bi + shelf_y as usize) % book_colors.len()],
                0.0,
            );
        }
    }

    // Framed indie-studio wall posters along left wall.
    for (pz, inner) in [
        (-0.25_f32, [0.95, 0.72, 0.42, 1.0]),
        (1.25, [0.48, 0.78, 0.74, 1.0]),
    ] {
        spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            Vec3::new(-7.24, 2.25, pz),
            Vec3::new(0.015, 0.48, 0.38),
            0.0,
            [0.34, 0.24, 0.17, 1.0],
            0.0,
        );
        spawn_box_raw(
            engine,
            assets,
            assets.matte_no_cast,
            Vec3::new(-7.198, 2.25, pz),
            Vec3::new(0.012, 0.40, 0.30),
            0.0,
            inner,
            0.12,
        );
    }

    // Wall clock between window and whiteboard.
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        Vec3::new(0.22, 2.74, -5.335),
        Vec3::new(0.24, 0.24, 0.020),
        0.0,
        [0.38, 0.27, 0.19, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(0.22, 2.74, -5.295),
        Vec3::new(0.19, 0.19, 0.012),
        0.0,
        [0.96, 0.94, 0.89, 1.0],
        0.20,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.metal_dark,
        Vec3::new(0.22, 2.815, -5.265),
        Vec3::new(0.015, 0.070, 0.008),
        0.0,
        [0.20, 0.22, 0.24, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.metal_dark,
        Vec3::new(0.275, 2.74, -5.265),
        Vec3::new(0.050, 0.015, 0.008),
        0.0,
        [0.82, 0.32, 0.28, 1.0],
        0.0,
    );

    door_hinge
}

fn build_pendant_lights(engine: &mut EngineWorld, assets: &SharedAssets) -> PendantRig {
    let mut roots = Vec::with_capacity(2);
    let mut shades = Vec::with_capacity(2);
    let mut bulbs = Vec::with_capacity(2);
    let mut lights = Vec::with_capacity(2);

    for px in [-2.2_f32, 2.8] {
        let p_root = engine.spawn_empty(LocalTransform::default());
        let cord = spawn_cyl_raw(
            engine,
            assets,
            assets.metal_dark,
            Vec3::new(px, 3.85, -3.65),
            0.03,
            0.55,
            [0.24, 0.22, 0.20, 1.0],
            0.0,
        );
        let shade = spawn_cyl_raw(
            engine,
            assets,
            assets.metal_brass,
            Vec3::new(px, 3.55, -3.65),
            0.26,
            0.16,
            [0.84, 0.66, 0.38, 1.0],
            0.05,
        );
        let bulb = spawn_cyl_raw(
            engine,
            assets,
            assets.unshadowed,
            Vec3::new(px, 3.46, -3.65),
            0.12,
            0.06,
            [1.0, 0.92, 0.72, 1.0],
            0.95,
        );
        let _ = engine.set_parent(cord, p_root);
        let _ = engine.set_parent(shade, p_root);
        let _ = engine.set_parent(bulb, p_root);
        spawn_prop_collider(
            engine,
            Some(p_root),
            Vec3::new(px, 3.55, -3.65),
            Vec3::new(0.36, 0.32, 0.36),
            LAMP_HIT_ID,
            PRIORITY_PROP,
        );
        let light = engine.spawn_empty(LocalTransform::from_xyz(px, 3.25, -3.65));
        let _ = engine.world.insert_one(
            light,
            PointLight {
                color: rgb_srgb_to_linear([1.0, 0.88, 0.66]),
                intensity: 1.35,
                range: 9.0,
                enabled: true,
            },
        );
        roots.push(p_root);
        shades.push(shade);
        bulbs.push(bulb);
        lights.push(light);
    }

    PendantRig {
        roots: [roots[0], roots[1]],
        shades: [shades[0], shades[1]],
        bulbs: [bulbs[0], bulbs[1]],
        lights: [lights[0], lights[1]],
    }
}

fn build_cafe_and_cooler(engine: &mut EngineWorld, assets: &SharedAssets) -> CafeRig {
    let cafe_pos = Vec3::new(5.5, 0.0, -3.5);
    let root = engine.spawn_empty(LocalTransform::default());
    spawn_prop_collider(
        engine,
        Some(root),
        cafe_pos + Vec3::new(0.0, 0.78, 0.0),
        Vec3::new(1.30, 0.85, 0.72),
        CAFE_HIT_ID,
        PRIORITY_PROP,
    );

    let cab = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        cafe_pos + Vec3::new(0.0, 0.42, 0.0),
        Vec3::new(1.12, 0.42, 0.54),
        0.0,
        [0.44, 0.30, 0.21, 1.0],
        0.0,
    );
    let counter = spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        cafe_pos + Vec3::new(0.0, 0.87, 0.02),
        Vec3::new(1.18, 0.045, 0.58),
        0.0,
        [0.72, 0.54, 0.36, 1.0],
        0.0,
    );
    let espresso = spawn_box_raw(
        engine,
        assets,
        assets.metal_dark,
        cafe_pos + Vec3::new(-0.42, 1.15, -0.04),
        Vec3::new(0.28, 0.24, 0.25),
        0.0,
        [0.24, 0.28, 0.30, 1.0],
        0.0,
    );
    let status_led = spawn_box_raw(
        engine,
        assets,
        assets.unshadowed,
        cafe_pos + Vec3::new(-0.42, 1.28, 0.22),
        Vec3::new(0.04, 0.03, 0.02),
        0.0,
        [0.37, 0.83, 0.55, 1.0],
        0.8,
    );
    let mug = spawn_cyl_raw(
        engine,
        assets,
        assets.satin_plastic,
        cafe_pos + Vec3::new(0.18, 1.01, 0.12),
        0.08,
        0.15,
        [0.95, 0.93, 0.88, 1.0],
        0.0,
    );
    let plate = spawn_cyl_raw(
        engine,
        assets,
        assets.satin_plastic,
        cafe_pos + Vec3::new(0.68, 0.95, 0.05),
        0.16,
        0.04,
        [0.88, 0.84, 0.78, 1.0],
        0.0,
    );
    let pastry = spawn_box_raw(
        engine,
        assets,
        assets.matte,
        cafe_pos + Vec3::new(0.68, 1.01, 0.05),
        Vec3::new(0.09, 0.045, 0.06),
        0.0,
        [0.86, 0.58, 0.24, 1.0],
        0.0,
    );
    for e in [cab, counter, espresso, status_led, mug, plate, pastry] {
        let _ = engine.set_parent(e, root);
    }

    let steam_puffs = (0..6)
        .map(|_| {
            spawn_box_raw(
                engine,
                assets,
                assets.unshadowed,
                cafe_pos + Vec3::new(0.18, 1.22, 0.12),
                Vec3::splat(0.04),
                0.0,
                [0.95, 0.95, 0.96, 1.0],
                0.35,
            )
        })
        .collect();

    // Water cooler.
    let cooler = Vec3::new(6.88, 0.0, -4.35);
    spawn_box_raw(
        engine,
        assets,
        assets.satin_plastic,
        cooler + Vec3::new(0.0, 0.52, 0.0),
        Vec3::new(0.22, 0.52, 0.22),
        0.0,
        [0.90, 0.92, 0.94, 1.0],
        0.0,
    );
    spawn_cyl_raw(
        engine,
        assets,
        assets.satin_plastic,
        cooler + Vec3::new(0.0, 1.24, 0.0),
        0.16,
        0.38,
        [0.36, 0.74, 0.94, 1.0],
        0.22,
    );

    let cafe_light = engine.spawn_empty(LocalTransform::from_xyz(cafe_pos.x, 1.75, cafe_pos.z));
    let _ = engine.world.insert_one(
        cafe_light,
        PointLight {
            color: rgb_srgb_to_linear([1.0, 0.82, 0.56]),
            intensity: 0.95,
            range: 5.8,
            enabled: true,
        },
    );

    CafeRig {
        root,
        status_led,
        steam_puffs,
        cafe_light,
    }
}

fn build_lounge_area(engine: &mut EngineWorld, assets: &SharedAssets) -> LoungeRig {
    let outer_rug = spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(-4.5, 0.012, 2.0),
        Vec3::new(2.2, 0.004, 2.45),
        0.0,
        [0.68, 0.38, 0.28, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte_no_cast,
        Vec3::new(-4.5, 0.022, 2.0),
        Vec3::new(1.75, 0.004, 2.00),
        0.0,
        [0.82, 0.76, 0.65, 1.0],
        0.0,
    );

    let lamp = Vec3::new(-6.05, 0.0, 0.35);
    let floor_lamp_root = engine.spawn_empty(LocalTransform::default());
    let lamp_base = spawn_cyl_raw(
        engine,
        assets,
        assets.metal_dark,
        lamp + Vec3::new(0.0, 0.04, 0.0),
        0.22,
        0.08,
        [0.34, 0.26, 0.20, 1.0],
        0.0,
    );
    let lamp_pole = spawn_cyl_raw(
        engine,
        assets,
        assets.metal_brass,
        lamp + Vec3::new(0.0, 1.15, 0.0),
        0.035,
        2.2,
        [0.82, 0.68, 0.36, 1.0],
        0.0,
    );
    let floor_lamp_shade = spawn_cyl_raw(
        engine,
        assets,
        assets.unshadowed,
        lamp + Vec3::new(0.18, 2.18, 0.18),
        0.24,
        0.24,
        [1.0, 0.88, 0.60, 1.0],
        0.72,
    );
    let _ = engine.set_parent(lamp_base, floor_lamp_root);
    let _ = engine.set_parent(lamp_pole, floor_lamp_root);
    let _ = engine.set_parent(floor_lamp_shade, floor_lamp_root);
    spawn_prop_collider(
        engine,
        Some(floor_lamp_root),
        Vec3::new(-5.95, 1.45, 0.45),
        Vec3::new(0.42, 1.25, 0.42),
        LAMP_HIT_ID,
        PRIORITY_PROP,
    );
    let floor_lamp_light = engine.spawn_empty(LocalTransform::from_translation(
        lamp + Vec3::new(0.24, 2.02, 0.24),
    ));
    let _ = engine.world.insert_one(
        floor_lamp_light,
        PointLight {
            color: rgb_srgb_to_linear([1.0, 0.82, 0.50]),
            intensity: 1.10,
            range: 7.2,
            enabled: true,
        },
    );

    // L-sofa + backrest + armrests + throw pillows.
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-5.70, 0.30, 2.0),
        Vec3::new(0.66, 0.26, 1.38),
        0.0,
        [0.24, 0.44, 0.48, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-6.20, 0.66, 2.0),
        Vec3::new(0.20, 0.38, 1.38),
        0.0,
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-5.70, 0.52, 0.68),
        Vec3::new(0.66, 0.22, 0.14),
        0.0,
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-5.70, 0.52, 3.32),
        Vec3::new(0.66, 0.22, 0.14),
        0.0,
        [0.28, 0.50, 0.54, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-5.88, 0.66, 1.15),
        Vec3::new(0.12, 0.18, 0.18),
        0.25,
        [0.95, 0.68, 0.32, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        Vec3::new(-5.88, 0.66, 2.82),
        Vec3::new(0.12, 0.18, 0.18),
        -0.25,
        [0.90, 0.46, 0.38, 1.0],
        0.0,
    );

    // Oak coffee table + legs + mug + notebook.
    let table = Vec3::new(-3.85, 0.0, 2.0);
    spawn_box_raw(
        engine,
        assets,
        assets.satin_wood,
        table + Vec3::new(0.0, 0.38, 0.0),
        Vec3::new(0.46, 0.04, 0.84),
        0.0,
        [0.64, 0.45, 0.30, 1.0],
        0.0,
    );
    for (lx, lz) in [(-0.38, -0.72), (0.38, -0.72), (-0.38, 0.72), (0.38, 0.72)] {
        spawn_box_raw(
            engine,
            assets,
            assets.satin_wood,
            table + Vec3::new(lx, 0.18, lz),
            Vec3::new(0.04, 0.18, 0.04),
            0.0,
            [0.36, 0.25, 0.17, 1.0],
            0.0,
        );
    }
    spawn_cyl_raw(
        engine,
        assets,
        assets.satin_plastic,
        table + Vec3::new(0.10, 0.47, -0.25),
        0.06,
        0.10,
        [0.95, 0.94, 0.90, 1.0],
        0.0,
    );
    spawn_box_raw(
        engine,
        assets,
        assets.matte,
        table + Vec3::new(-0.08, 0.43, 0.24),
        Vec3::new(0.14, 0.018, 0.18),
        0.0,
        [0.96, 0.84, 0.52, 1.0],
        0.0,
    );

    LoungeRig {
        outer_rug,
        floor_lamp_root,
        floor_lamp_shade,
        floor_lamp_light,
    }
}

fn spawn_plant(engine: &mut EngineWorld, assets: &SharedAssets, base: Vec3, scale: f32) {
    spawn_cyl_raw(
        engine,
        assets,
        assets.matte,
        base + Vec3::new(0.0, 0.25 * scale, 0.0),
        0.26 * scale,
        0.50 * scale,
        [0.72, 0.41, 0.28, 1.0],
        0.0,
    );
    spawn_cyl_raw(
        engine,
        assets,
        assets.satin_wood,
        base + Vec3::new(0.0, 0.52 * scale, 0.0),
        0.06 * scale,
        0.48 * scale,
        [0.42, 0.29, 0.20, 1.0],
        0.0,
    );
    for (ox, oy, oz) in [
        (-0.20, 0.74, 0.10),
        (0.20, 0.70, -0.10),
        (0.0, 0.94, 0.12),
        (0.06, 0.82, -0.20),
    ] {
        spawn_box_raw(
            engine,
            assets,
            assets.matte,
            base + Vec3::new(ox * scale, oy * scale, oz * scale),
            Vec3::splat(0.22 * scale),
            ox * 2.5,
            [0.25, 0.60, 0.39, 1.0],
            0.0,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_character_rig(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    pos: Vec3,
    yaw: f32,
    shirt_color: [f32; 4],
    scale: f32,
    seed: u64,
    pick: Option<(&str, i32)>,
) -> CharacterRig {
    let root = engine.spawn_empty(LocalTransform::from_trs(
        pos,
        Quat::from_rotation_y(yaw),
        Vec3::splat(scale),
    ));
    if let Some((id, priority)) = pick {
        let _ = engine.world.insert(
            root,
            (
                Pickable::new(id),
                PickCollider::new(
                    Aabb {
                        min: Vec3::new(-0.36, 0.0, -0.34),
                        max: Vec3::new(0.36, 1.32, 0.34),
                    },
                    priority,
                ),
            ),
        );
    }

    let mut all_meshes = Vec::new();
    let selection_ring = spawn_child_box(
        engine,
        assets,
        root,
        assets.unshadowed,
        Vec3::new(0.0, 0.02, 0.0),
        Vec3::new(0.40, 0.02, 0.40),
        0.0,
        [0.44, 0.84, 0.78, 1.0],
        0.55,
    );
    set_visible(engine, selection_ring, false);
    all_meshes.push(selection_ring);

    let pants = [0.16, 0.20, 0.26, 1.0];
    let shoes = [0.24, 0.17, 0.14, 1.0];
    let left_leg = spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(-0.08, 0.21, 0.0),
        Vec3::new(0.07, 0.18, 0.09),
        0.0,
        pants,
        0.0,
    );
    let left_shoe = spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(-0.08, 0.04, 0.02),
        Vec3::new(0.075, 0.04, 0.11),
        0.0,
        shoes,
        0.0,
    );
    let right_leg = spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(0.08, 0.21, 0.0),
        Vec3::new(0.07, 0.18, 0.09),
        0.0,
        pants,
        0.0,
    );
    let right_shoe = spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(0.08, 0.04, 0.02),
        Vec3::new(0.075, 0.04, 0.11),
        0.0,
        shoes,
        0.0,
    );
    all_meshes.extend([left_leg, left_shoe, right_leg, right_shoe]);

    let body_pivot = engine.spawn_empty(LocalTransform::from_xyz(0.0, 0.56, 0.0));
    let _ = engine.set_parent(body_pivot, root);

    let torso = spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::ZERO,
        Vec3::new(0.21, 0.21, 0.14),
        0.0,
        shirt_color,
        0.05,
    );
    let left_arm = spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(-0.27, -0.02, 0.03),
        Vec3::new(0.06, 0.17, 0.07),
        0.0,
        shirt_color,
        0.05,
    );
    let right_arm = spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(0.27, -0.02, 0.03),
        Vec3::new(0.06, 0.17, 0.07),
        0.0,
        shirt_color,
        0.05,
    );
    all_meshes.extend([torso, left_arm, right_arm]);

    let head_pivot = engine.spawn_empty(LocalTransform::from_xyz(0.0, 0.40, 0.0));
    let _ = engine.set_parent(head_pivot, body_pivot);

    let skin = [0.95, 0.80, 0.68, 1.0];
    let head = spawn_child_box(
        engine,
        assets,
        head_pivot,
        assets.matte,
        Vec3::ZERO,
        Vec3::splat(0.185),
        0.0,
        skin,
        0.0,
    );
    all_meshes.push(head);
    for ex in [-0.07_f32, 0.07] {
        all_meshes.push(spawn_child_box(
            engine,
            assets,
            head_pivot,
            assets.matte,
            Vec3::new(ex, 0.01, 0.188),
            Vec3::splat(0.024),
            0.0,
            [0.14, 0.16, 0.20, 1.0],
            0.0,
        ));
    }

    let hair_palette = [
        [0.24, 0.17, 0.13, 1.0],
        [0.45, 0.26, 0.16, 1.0],
        [0.76, 0.42, 0.20, 1.0],
        [0.86, 0.72, 0.40, 1.0],
        [0.18, 0.20, 0.24, 1.0],
    ];
    let hair_col = hair_palette[(seed as usize) % hair_palette.len()];
    let hair_h = match (seed >> 4) % 3 {
        0 => 0.06,
        1 => 0.09,
        _ => 0.07,
    };
    all_meshes.push(spawn_child_box(
        engine,
        assets,
        head_pivot,
        assets.matte,
        Vec3::new(0.0, 0.175, 0.0),
        Vec3::new(0.195, hair_h, 0.195),
        0.0,
        hair_col,
        0.0,
    ));
    all_meshes.push(spawn_child_box(
        engine,
        assets,
        head_pivot,
        assets.matte,
        Vec3::new(0.0, 0.02, -0.175),
        Vec3::new(0.19, 0.15, 0.03),
        0.0,
        hair_col,
        0.0,
    ));
    if (seed >> 8).is_multiple_of(3) {
        for hx in [-0.205_f32, 0.205] {
            all_meshes.push(spawn_child_box(
                engine,
                assets,
                head_pivot,
                assets.satin_plastic,
                Vec3::new(hx, 0.02, 0.0),
                Vec3::new(0.03, 0.08, 0.07),
                0.0,
                [0.24, 0.27, 0.30, 1.0],
                0.0,
            ));
        }
    }

    let zzz_cubes = [0, 1, 2].map(|zi| {
        let e = spawn_child_box(
            engine,
            assets,
            head_pivot,
            assets.unshadowed,
            Vec3::new(0.18 + zi as f32 * 0.10, 0.24, 0.0),
            Vec3::splat(0.05),
            0.0,
            [0.64, 0.80, 0.96, 1.0],
            0.65,
        );
        set_visible(engine, e, false);
        e
    });

    CharacterRig {
        root,
        all_meshes,
        selection_ring,
        left_leg,
        left_shoe,
        right_leg,
        right_shoe,
        body_pivot,
        torso,
        left_arm,
        right_arm,
        head_pivot,
        zzz_cubes,
        scale,
    }
}

#[allow(clippy::too_many_arguments)]
fn update_character_pose(
    engine: &mut EngineWorld,
    rig: &CharacterRig,
    pos: Vec3,
    yaw: f32,
    shirt_color: [f32; 4],
    mood: WorkerMood,
    anim_t: f32,
    is_walking: bool,
    selected: bool,
) {
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.root) {
        lt.translation = pos;
        lt.rotation = Quat::from_rotation_y(yaw);
        lt.scale = Vec3::splat(rig.scale);
    }

    set_visible(engine, rig.selection_ring, selected);
    let shirt_em = if matches!(mood, WorkerMood::Napping | WorkerMood::Completed) {
        0.08
    } else {
        0.14
    };
    set_color_emissive(engine, rig.torso, shirt_color, shirt_em);
    set_color_emissive(engine, rig.left_arm, shirt_color, shirt_em);
    set_color_emissive(engine, rig.right_arm, shirt_color, shirt_em);

    let bob = if is_walking {
        (anim_t * 11.0).sin().abs() * 0.055
    } else {
        match mood {
            WorkerMood::Typing | WorkerMood::Thinking => (anim_t * 8.5).sin().abs() * 0.035,
            WorkerMood::WaitingApproval => (anim_t * 4.5).sin().abs() * 0.06,
            _ => 0.0,
        }
    };
    let head_drop = if !is_walking && mood == WorkerMood::Napping {
        -0.11
    } else {
        0.0
    };
    let stride = if is_walking {
        (anim_t * 11.0).sin() * 0.14
    } else {
        0.0
    };

    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.left_leg) {
        lt.translation.z = stride;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.left_shoe) {
        lt.translation.z = stride + 0.02;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.right_leg) {
        lt.translation.z = -stride;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.right_shoe) {
        lt.translation.z = -stride + 0.02;
    }

    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.body_pivot) {
        lt.translation.y = 0.56 + bob;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.head_pivot) {
        lt.translation.y = 0.40 + head_drop;
    }

    let (l_arm_y, l_arm_z, r_arm_y, r_arm_z) = if is_walking {
        (-0.02, -stride * 0.9, -0.02, stride * 0.9)
    } else {
        match mood {
            WorkerMood::Typing => (
                (anim_t * 16.0).sin() * 0.04,
                0.16,
                -(anim_t * 16.0).sin() * 0.04,
                0.16,
            ),
            WorkerMood::WaitingApproval => (-0.02, 0.04, 0.30 + (anim_t * 7.0).sin() * 0.08, 0.10),
            WorkerMood::Thinking => (-0.02, 0.04, 0.20, 0.14),
            _ => (-0.03, 0.03, -0.03, 0.03),
        }
    };
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.left_arm) {
        lt.translation = Vec3::new(-0.27, l_arm_y, l_arm_z);
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.right_arm) {
        lt.translation = Vec3::new(0.27, r_arm_y, r_arm_z);
    }

    let napping = !is_walking && mood == WorkerMood::Napping;
    for (zi, &z_cube) in rig.zzz_cubes.iter().enumerate() {
        set_visible(engine, z_cube, napping);
        if napping {
            let phase = (anim_t * 0.65 + zi as f32 * 0.33).fract();
            if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(z_cube) {
                lt.translation = Vec3::new(0.18 + zi as f32 * 0.10, 0.24 + phase * 0.52, 0.0);
                lt.scale = Vec3::splat((0.055 - phase * 0.025) * 2.0);
            }
        }
    }
}

fn spawn_cat_rig(engine: &mut EngineWorld, assets: &SharedAssets) -> CatRig {
    let root = engine.spawn_empty(LocalTransform::from_xyz(-4.2, 0.0, 3.25));
    let _ = engine.world.insert(
        root,
        (
            Pickable::new(PET_CAT_HIT_ID),
            PickCollider::new(
                Aabb {
                    min: Vec3::new(-0.34, 0.0, -0.36),
                    max: Vec3::new(0.34, 0.65, 0.36),
                },
                PRIORITY_PET,
            ),
        ),
    );
    let body_pivot = engine.spawn_empty(LocalTransform::from_xyz(0.0, 0.16, 0.0));
    let _ = engine.set_parent(body_pivot, root);

    let ginger = [0.92, 0.58, 0.28, 1.0];
    let cream = [0.98, 0.90, 0.78, 1.0];
    let mut all_meshes = Vec::new();

    all_meshes.push(spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::ZERO,
        Vec3::new(0.13, 0.11, 0.22),
        0.0,
        ginger,
        0.0,
    ));
    all_meshes.push(spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(0.0, 0.11, 0.19),
        Vec3::new(0.11, 0.10, 0.11),
        0.0,
        ginger,
        0.0,
    ));
    all_meshes.push(spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(0.0, -0.01, 0.20),
        Vec3::new(0.08, 0.07, 0.04),
        0.0,
        cream,
        0.0,
    ));
    for ex in [-0.07_f32, 0.07] {
        all_meshes.push(spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(ex, 0.23, 0.20),
            Vec3::new(0.025, 0.05, 0.025),
            0.0,
            ginger,
            0.0,
        ));
    }
    let tail = spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(0.0, 0.11, -0.25),
        Vec3::new(0.03, 0.035, 0.14),
        0.0,
        ginger,
        0.0,
    );
    all_meshes.push(tail);

    let hearts = [0, 1].map(|_| {
        let h = spawn_child_box(
            engine,
            assets,
            root,
            assets.unshadowed,
            Vec3::new(0.0, 0.55, 0.0),
            Vec3::splat(0.04),
            0.0,
            [1.0, 0.48, 0.60, 1.0],
            0.9,
        );
        set_visible(engine, h, false);
        h
    });

    CatRig {
        root,
        all_meshes,
        body_pivot,
        tail,
        hearts,
    }
}

fn update_cat_pose(
    engine: &mut EngineWorld,
    rig: &CatRig,
    pos: Vec3,
    yaw: f32,
    elapsed: f32,
    happy_remaining: f32,
) {
    let is_happy = happy_remaining > 0.0;
    let bob = if is_happy {
        (elapsed * 12.0).sin().abs() * 0.09
    } else {
        (elapsed * 6.0).sin().abs() * 0.03
    };
    let wag = (elapsed * if is_happy { 11.0 } else { 5.0 }).sin() * 0.65;

    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.root) {
        lt.translation = pos;
        lt.rotation = Quat::from_rotation_y(yaw);
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.body_pivot) {
        lt.translation.y = 0.16 + bob;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.tail) {
        lt.translation.x = wag * 0.10;
        lt.rotation = Quat::from_rotation_y(wag);
    }
    for (hi, &h) in rig.hearts.iter().enumerate() {
        set_visible(engine, h, is_happy);
        if is_happy {
            let phase = (elapsed * 1.4 + hi as f32 * 0.45).fract();
            if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(h) {
                lt.translation = Vec3::new((hi as f32 - 0.5) * 0.18, 0.52 + phase * 0.36, 0.0);
                lt.scale = Vec3::splat(2.0 * 0.045 * (1.0 - phase * 0.4));
            }
        }
    }
}

fn spawn_dog_rig(engine: &mut EngineWorld, assets: &SharedAssets) -> DogRig {
    let root = engine.spawn_empty(LocalTransform::from_xyz(2.4, 0.0, 1.95));
    let _ = engine.world.insert(
        root,
        (
            Pickable::new(PET_DOG_HIT_ID),
            PickCollider::new(
                Aabb {
                    min: Vec3::new(-0.38, 0.0, -0.42),
                    max: Vec3::new(0.38, 0.72, 0.46),
                },
                PRIORITY_PET,
            ),
        ),
    );
    let body_pivot = engine.spawn_empty(LocalTransform::from_xyz(0.0, 0.22, 0.0));
    let _ = engine.set_parent(body_pivot, root);

    let golden = [0.90, 0.68, 0.30, 1.0];
    let white = [0.97, 0.94, 0.88, 1.0];
    let dark = [0.22, 0.16, 0.12, 1.0];
    let mut all_meshes = vec![
        spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::ZERO,
            Vec3::new(0.16, 0.13, 0.27),
            0.0,
            golden,
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(0.0, -0.02, 0.23),
            Vec3::new(0.12, 0.10, 0.06),
            0.0,
            white,
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(0.0, 0.14, 0.23),
            Vec3::new(0.13, 0.12, 0.13),
            0.0,
            golden,
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(0.0, 0.10, 0.37),
            Vec3::new(0.06, 0.05, 0.06),
            0.0,
            white,
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(0.0, 0.13, 0.43),
            Vec3::new(0.025, 0.02, 0.02),
            0.0,
            dark,
            0.0,
        ),
    ];
    for ex in [-0.14_f32, 0.14] {
        all_meshes.push(spawn_child_box(
            engine,
            assets,
            body_pivot,
            assets.matte,
            Vec3::new(ex, 0.18, 0.21),
            Vec3::new(0.03, 0.08, 0.04),
            0.0,
            golden,
            0.0,
        ));
    }
    let tail = spawn_child_box(
        engine,
        assets,
        body_pivot,
        assets.matte,
        Vec3::new(0.0, 0.09, -0.29),
        Vec3::new(0.04, 0.04, 0.08),
        0.0,
        white,
        0.0,
    );
    all_meshes.push(tail);

    let leg_coords = [
        (-0.09_f32, 0.15_f32),
        (0.09, 0.15),
        (-0.09, -0.15),
        (0.09, -0.15),
    ];
    let legs = leg_coords.map(|(lx, lz)| {
        let e = spawn_child_box(
            engine,
            assets,
            root,
            assets.matte,
            Vec3::new(lx, 0.08, lz),
            Vec3::new(0.04, 0.08, 0.04),
            0.0,
            white,
            0.0,
        );
        all_meshes.push(e);
        e
    });

    let hearts = [0, 1].map(|_| {
        let h = spawn_child_box(
            engine,
            assets,
            root,
            assets.unshadowed,
            Vec3::new(0.0, 0.65, 0.0),
            Vec3::splat(0.05),
            0.0,
            [1.0, 0.48, 0.60, 1.0],
            0.9,
        );
        set_visible(engine, h, false);
        h
    });

    DogRig {
        root,
        all_meshes,
        body_pivot,
        legs,
        tail,
        hearts,
    }
}

fn update_dog_pose(
    engine: &mut EngineWorld,
    rig: &DogRig,
    pos: Vec3,
    yaw: f32,
    elapsed: f32,
    happy_remaining: f32,
) {
    let is_happy = happy_remaining > 0.0;
    let bob = if is_happy {
        (elapsed * 14.0).sin().abs() * 0.11
    } else {
        (elapsed * 7.5).sin().abs() * 0.04
    };
    let wag = (elapsed * if is_happy { 18.0 } else { 9.0 }).sin() * 0.72;

    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.root) {
        lt.translation = pos;
        lt.rotation = Quat::from_rotation_y(yaw);
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.body_pivot) {
        lt.translation.y = 0.22 + bob;
    }
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.tail) {
        lt.translation.x = wag * 0.08;
        lt.rotation = Quat::from_rotation_y(wag);
    }
    let leg_z = [0.15_f32, 0.15, -0.15, -0.15];
    for (idx, &leg) in rig.legs.iter().enumerate() {
        let swing = (elapsed * 8.0 + if idx % 2 == 0 { 0.0 } else { PI }).sin() * 0.05;
        if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(leg) {
            lt.translation.z = leg_z[idx] + swing;
        }
    }
    for (hi, &h) in rig.hearts.iter().enumerate() {
        set_visible(engine, h, is_happy);
        if is_happy {
            let phase = (elapsed * 1.5 + hi as f32 * 0.45).fract();
            if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(h) {
                lt.translation = Vec3::new((hi as f32 - 0.5) * 0.22, 0.62 + phase * 0.38, 0.0);
                lt.scale = Vec3::splat(2.0 * 0.05 * (1.0 - phase * 0.4));
            }
        }
    }
}

fn spawn_desk_rig(engine: &mut EngineWorld, assets: &SharedAssets, desk: &DeskEntity) -> DeskRig {
    let root = engine.spawn_empty(LocalTransform::from_translation(desk.desk_world));
    let _ = engine.world.insert(
        root,
        (
            Pickable::new(&desk.data.session_id),
            PickCollider::new(
                Aabb {
                    min: Vec3::new(-1.18, 0.0, -0.68),
                    max: Vec3::new(1.18, 1.35, 1.05),
                },
                PRIORITY_DESK,
            ),
        ),
    );

    let halo_pad = spawn_child_box(
        engine,
        assets,
        root,
        assets.unshadowed,
        Vec3::new(0.0, 0.019, 0.12),
        Vec3::new(1.18, 0.004, 0.82),
        0.0,
        [0.36, 0.80, 0.74, 1.0],
        0.5,
    );
    set_visible(engine, halo_pad, false);

    // Desktop, mat, legs, keyboard, mouse.
    spawn_child_box(
        engine,
        assets,
        root,
        assets.satin_wood,
        Vec3::new(0.0, 0.74, 0.0),
        Vec3::new(1.04, 0.045, 0.58),
        0.0,
        [0.82, 0.68, 0.50, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        root,
        assets.matte_no_cast,
        Vec3::new(0.04, 0.79, 0.10),
        Vec3::new(0.46, 0.006, 0.24),
        0.0,
        [0.16, 0.28, 0.29, 1.0],
        0.0,
    );
    for (lx, lz) in [(-0.92, -0.46), (0.92, -0.46), (-0.92, 0.46), (0.92, 0.46)] {
        spawn_child_box(
            engine,
            assets,
            root,
            assets.metal_dark,
            Vec3::new(lx, 0.36, lz),
            Vec3::new(0.045, 0.36, 0.045),
            0.0,
            [0.19, 0.21, 0.23, 1.0],
            0.0,
        );
    }
    spawn_child_box(
        engine,
        assets,
        root,
        assets.satin_plastic,
        Vec3::new(-0.02, 0.805, 0.12),
        Vec3::new(0.22, 0.012, 0.08),
        0.0,
        [0.24, 0.27, 0.30, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        root,
        assets.satin_plastic,
        Vec3::new(0.32, 0.805, 0.12),
        Vec3::new(0.045, 0.012, 0.065),
        0.0,
        [0.28, 0.32, 0.35, 1.0],
        0.0,
    );

    // Context bar track + dynamic fill bar.
    spawn_child_box(
        engine,
        assets,
        root,
        assets.metal_dark,
        Vec3::new(0.0, 0.74, 0.60),
        Vec3::new(0.86, 0.025, 0.012),
        0.0,
        [0.14, 0.18, 0.20, 1.0],
        0.0,
    );
    let fill_bar = spawn_child_box(
        engine,
        assets,
        root,
        assets.unshadowed,
        Vec3::new(0.0, 0.74, 0.626),
        Vec3::new(0.42, 0.022, 0.008),
        0.0,
        [0.36, 0.82, 0.76, 1.0],
        0.55,
    );

    // Desk lamp + ceramic mug.
    spawn_child_box(
        engine,
        assets,
        root,
        assets.metal_dark,
        Vec3::new(-0.82, 0.90, -0.26),
        Vec3::new(0.035, 0.12, 0.035),
        0.0,
        [0.24, 0.26, 0.28, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        root,
        assets.unshadowed,
        Vec3::new(-0.78, 1.04, -0.23),
        Vec3::new(0.10, 0.05, 0.10),
        0.0,
        [1.0, 0.88, 0.54, 1.0],
        0.85,
    );
    spawn_child_cyl(
        engine,
        assets,
        root,
        assets.satin_plastic,
        Vec3::new(0.66, 0.84, 0.16),
        0.05,
        0.10,
        [0.92, 0.44, 0.34, 1.0],
        0.0,
    );

    // Physical context clutter (papers, second mug, sticky stack, red stack).
    let clutter = [
        spawn_child_box(
            engine,
            assets,
            root,
            assets.matte,
            Vec3::new(-0.62, 0.82, 0.14),
            Vec3::new(0.13, 0.035, 0.17),
            0.12,
            [0.94, 0.92, 0.86, 1.0],
            0.0,
        ),
        spawn_child_cyl(
            engine,
            assets,
            root,
            assets.satin_plastic,
            Vec3::new(0.82, 0.84, 0.02),
            0.05,
            0.10,
            [0.38, 0.72, 0.82, 1.0],
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            root,
            assets.matte,
            Vec3::new(-0.56, 0.86, 0.08),
            Vec3::new(0.12, 0.028, 0.16),
            -0.18,
            [1.0, 0.84, 0.42, 1.0],
            0.0,
        ),
        spawn_child_box(
            engine,
            assets,
            root,
            assets.matte,
            Vec3::new(-0.60, 0.91, 0.18),
            Vec3::new(0.12, 0.04, 0.15),
            0.28,
            [0.96, 0.62, 0.58, 1.0],
            0.0,
        ),
    ];

    // Monitors (1..=3).
    let monitor_layouts: &[(f32, f32)] = match desk.data.monitor_count {
        3 => &[(-0.48, 0.24), (0.04, 0.0), (0.56, -0.24)],
        2 => &[(-0.27, 0.14), (0.31, -0.14)],
        _ => &[(0.04, 0.0)],
    };
    let mut monitors = Vec::with_capacity(monitor_layouts.len());
    for &(mx, yaw) in monitor_layouts {
        let base_local = Vec3::new(mx, 1.00, -0.26);
        let rot = Quat::from_rotation_y(yaw);
        spawn_child_box(
            engine,
            assets,
            root,
            assets.metal_dark,
            base_local + Vec3::new(0.0, -0.14, 0.0),
            Vec3::new(0.04, 0.08, 0.04),
            yaw,
            [0.18, 0.20, 0.22, 1.0],
            0.0,
        );
        spawn_child_box(
            engine,
            assets,
            root,
            assets.satin_plastic,
            base_local,
            Vec3::new(0.25, 0.17, 0.024),
            yaw,
            [0.12, 0.14, 0.16, 1.0],
            0.0,
        );
        let screen = spawn_child_box(
            engine,
            assets,
            root,
            assets.unshadowed,
            base_local + rot * Vec3::new(0.0, 0.0, 0.038),
            Vec3::new(0.22, 0.14, 0.008),
            yaw,
            [0.08, 0.11, 0.14, 1.0],
            0.18,
        );
        let lines = [0, 1, 2, 3, 4].map(|_| {
            spawn_child_box(
                engine,
                assets,
                root,
                assets.unshadowed,
                base_local + rot * Vec3::new(-0.08, 0.0, 0.056),
                Vec3::new(0.09, 0.011, 0.006),
                yaw,
                [0.72, 0.80, 0.86, 1.0],
                0.85,
            )
        });
        monitors.push(MonitorRig {
            screen,
            lines,
            yaw,
            base_local,
        });
    }

    // Ergonomic desk chair.
    spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(0.0, 0.44, 0.74),
        Vec3::new(0.26, 0.05, 0.26),
        0.0,
        [0.18, 0.24, 0.27, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        root,
        assets.matte,
        Vec3::new(0.0, 0.76, 0.98),
        Vec3::new(0.24, 0.28, 0.05),
        0.0,
        [0.21, 0.28, 0.31, 1.0],
        0.0,
    );
    spawn_child_box(
        engine,
        assets,
        root,
        assets.metal_dark,
        Vec3::new(0.0, 0.22, 0.74),
        Vec3::new(0.05, 0.20, 0.05),
        0.0,
        [0.14, 0.16, 0.18, 1.0],
        0.0,
    );

    let worker_prio = if desk.data.mood == WorkerMood::WaitingApproval {
        PRIORITY_WAITING_WORKER
    } else {
        PRIORITY_WORKER
    };
    let worker = spawn_character_rig(
        engine,
        assets,
        desk.current_worker_world,
        desk.facing_yaw,
        agent_shirt_color(desk.data.agent_kind.as_deref()),
        1.0,
        hash_str(&desk.data.session_id),
        Some((&desk.data.session_id, worker_prio)),
    );

    let alert_diamond = spawn_child_box(
        engine,
        assets,
        worker.root,
        assets.unshadowed,
        Vec3::new(0.0, 1.78, 0.0),
        Vec3::new(0.11, 0.15, 0.11),
        0.0,
        [1.0, 0.78, 0.34, 1.0],
        0.95,
    );
    set_visible(engine, alert_diamond, false);

    DeskRig {
        root,
        halo_pad,
        fill_bar,
        clutter,
        monitors,
        monitor_count: desk.data.monitor_count,
        worker,
        alert_diamond,
        subagents: HashMap::new(),
    }
}

fn despawn_desk_rig(engine: &mut EngineWorld, rig: DeskRig) {
    engine.despawn_recursive(rig.root);
    engine.despawn_recursive(rig.worker.root);
    for (_, sub) in rig.subagents {
        engine.despawn_recursive(sub.character.root);
        engine.despawn_recursive(sub.laptop_base);
        engine.despawn_recursive(sub.laptop_screen);
    }
}

fn update_desk_rig(
    engine: &mut EngineWorld,
    assets: &SharedAssets,
    rig: &mut DeskRig,
    desk: &DeskEntity,
    desk_index: usize,
    elapsed: f32,
) {
    let is_waiting = desk.data.mood == WorkerMood::WaitingApproval;
    let is_selected = desk.data.is_selected;

    // Tiny deterministic vertical offset guarantees distinct Y planes so coplanar
    // desk surfaces (halo pads, tabletops) never z-fight.
    let y_micro_offset = (desk_index % 12) as f32 * 0.0006;
    if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.root) {
        lt.translation = desk.desk_world + Vec3::new(0.0, y_micro_offset, 0.0);
    }

    let show_halo = is_selected || is_waiting;
    set_visible(engine, rig.halo_pad, show_halo);
    if show_halo {
        let pulse = 0.45 + 0.35 * (elapsed * 4.0).sin().abs();
        let pad_color = if is_selected {
            [0.36, 0.80, 0.74, 1.0]
        } else {
            [1.0, 0.78, 0.34, 1.0]
        };
        set_color_emissive(engine, rig.halo_pad, pad_color, pulse);
    }

    let fill = desk.data.context_fill.clamp(0.0, 1.0);
    let show_fill = fill > 0.01;
    set_visible(engine, rig.fill_bar, show_fill);
    if show_fill {
        let bar_color = if fill > 0.85 {
            [1.0, 0.74, 0.28, 1.0]
        } else {
            [0.36, 0.82, 0.76, 1.0]
        };
        let half_w = 0.84 * fill;
        if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.fill_bar) {
            lt.translation = Vec3::new(-(0.84 - half_w), 0.74, 0.626);
            lt.scale = Vec3::new(half_w * 2.0, 0.044, 0.016);
        }
        set_color_emissive(engine, rig.fill_bar, bar_color, 0.55);
    }

    set_visible(engine, rig.clutter[0], fill > 0.30);
    set_visible(engine, rig.clutter[1], fill > 0.55);
    set_visible(engine, rig.clutter[2], fill > 0.55);
    set_visible(engine, rig.clutter[3], fill > 0.80);

    let screen_accent = tool_screen_color(desk.data.tool_kind, desk.data.mood);
    let screen_bg = if desk.data.mood == WorkerMood::Napping {
        [0.10, 0.13, 0.15, 1.0]
    } else {
        [0.08, 0.11, 0.14, 1.0]
    };
    let scroll_speed = match desk.data.mood {
        WorkerMood::Typing | WorkerMood::Thinking => 1.8,
        WorkerMood::Napping => 0.0,
        _ => 0.35,
    };
    let lines_on = desk.data.mood != WorkerMood::Napping;
    for (mi, mon) in rig.monitors.iter().enumerate() {
        set_color_emissive(engine, mon.screen, screen_bg, 0.18);
        let rot = Quat::from_rotation_y(mon.yaw);
        for (li, &line_e) in mon.lines.iter().enumerate() {
            set_visible(engine, line_e, lines_on);
            if lines_on {
                let phase = ((elapsed * scroll_speed + mi as f32 * 0.27 + li as f32 * 0.2).fract())
                    * 0.22
                    - 0.11;
                let line_w = 0.07 + (((li * 3 + mi) % 4) as f32) * 0.03;
                let line_x = -0.16 + line_w;
                let line_col = if li % 2 == 0 {
                    screen_accent
                } else {
                    [0.72, 0.80, 0.86, 1.0]
                };
                if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(line_e) {
                    lt.translation = mon.base_local + rot * Vec3::new(line_x, phase, 0.056);
                    lt.scale = Vec3::new(line_w * 2.0, 0.022, 0.012);
                }
                set_color_emissive(engine, line_e, line_col, 0.85);
            }
        }
    }

    if let Ok(mut pc) = engine.world.get::<&mut PickCollider>(rig.worker.root) {
        pc.priority = if is_waiting {
            PRIORITY_WAITING_WORKER
        } else {
            PRIORITY_WORKER
        };
    }
    update_character_pose(
        engine,
        &rig.worker,
        desk.current_worker_world,
        desk.facing_yaw,
        agent_shirt_color(desk.data.agent_kind.as_deref()),
        desk.data.mood,
        elapsed + desk.desk_world.x,
        desk.is_walking,
        is_selected,
    );

    set_visible(engine, rig.alert_diamond, is_waiting);
    if is_waiting {
        let bounce = (elapsed * 5.0).sin().abs() * 0.14;
        if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(rig.alert_diamond) {
            lt.translation = Vec3::new(0.0, 1.78 + bounce, 0.0);
            lt.rotation = Quat::from_rotation_y(elapsed * 2.4 - desk.facing_yaw);
        }
    }

    let active_subs: HashSet<&str> = desk.subagents.iter().map(|s| s.name.as_str()).collect();
    let stale_subs: Vec<String> = rig
        .subagents
        .keys()
        .filter(|name| !active_subs.contains(name.as_str()))
        .cloned()
        .collect();
    for name in stale_subs {
        if let Some(sub) = rig.subagents.remove(&name) {
            engine.despawn_recursive(sub.character.root);
            engine.despawn_recursive(sub.laptop_base);
            engine.despawn_recursive(sub.laptop_screen);
        }
    }

    for (idx, sub) in desk.subagents.iter().enumerate() {
        let sub_rig = rig.subagents.entry(sub.name.clone()).or_insert_with(|| {
            let character = spawn_character_rig(
                engine,
                assets,
                OFFICE_DOOR_POS,
                PI,
                [0.98, 0.76, 0.34, 1.0],
                0.68,
                hash_str(&sub.name),
                Some((&desk.data.session_id, PRIORITY_SUBAGENT)),
            );
            let laptop = sub.target_world + Vec3::new(0.0, 0.42, -0.34);
            let laptop_base = spawn_box_raw(
                engine,
                assets,
                assets.metal_dark,
                laptop,
                Vec3::new(0.15, 0.015, 0.11),
                0.0,
                [0.22, 0.25, 0.28, 1.0],
                0.0,
            );
            let laptop_screen = spawn_box_raw(
                engine,
                assets,
                assets.unshadowed,
                laptop + Vec3::new(0.0, 0.09, -0.09),
                Vec3::new(0.14, 0.09, 0.012),
                0.0,
                [0.37, 0.83, 0.55, 1.0],
                0.78,
            );
            SubagentRig {
                character,
                laptop_base,
                laptop_screen,
            }
        });

        update_character_pose(
            engine,
            &sub_rig.character,
            sub.current_world,
            sub.facing_yaw,
            [0.98, 0.76, 0.34, 1.0],
            if sub.is_walking {
                WorkerMood::Completed
            } else {
                WorkerMood::Typing
            },
            elapsed + idx as f32 * 0.9,
            sub.is_walking,
            false,
        );
        let seated = !sub.is_walking;
        set_visible(engine, sub_rig.laptop_base, seated);
        set_visible(engine, sub_rig.laptop_screen, seated);
        if seated {
            let laptop = sub.target_world + Vec3::new(0.0, 0.42, -0.34);
            if let Ok(mut lt) = engine.world.get::<&mut LocalTransform>(sub_rig.laptop_base) {
                lt.translation = laptop;
            }
            if let Ok(mut lt) = engine
                .world
                .get::<&mut LocalTransform>(sub_rig.laptop_screen)
            {
                lt.translation = laptop + Vec3::new(0.0, 0.09, -0.09);
            }
        }
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn agent_shirt_color(kind: Option<&str>) -> [f32; 4] {
    match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("claude") => [0.91, 0.55, 0.34, 1.0],
        Some("codex") => [0.35, 0.80, 0.54, 1.0],
        Some("antigravity") => [0.42, 0.80, 0.76, 1.0],
        Some("muse") => [0.78, 0.62, 0.96, 1.0],
        Some("grok") => [0.60, 0.68, 0.72, 1.0],
        _ => [0.44, 0.78, 0.74, 1.0],
    }
}

fn tool_screen_color(tool: ToolKind, mood: WorkerMood) -> [f32; 4] {
    match mood {
        WorkerMood::ErrorSpark => return [1.0, 0.48, 0.45, 1.0],
        WorkerMood::WaitingApproval => return [1.0, 0.78, 0.34, 1.0],
        WorkerMood::Napping => return [0.18, 0.24, 0.26, 1.0],
        _ => {}
    }
    match tool {
        ToolKind::Read => [0.48, 0.84, 0.78, 1.0],
        ToolKind::Edit => [0.37, 0.84, 0.55, 1.0],
        ToolKind::Execute => [1.0, 0.78, 0.34, 1.0],
        ToolKind::Search => [0.62, 0.78, 1.0, 1.0],
        ToolKind::Think => [0.82, 0.66, 1.0, 1.0],
        ToolKind::Other => [0.50, 0.82, 0.78, 1.0],
    }
}

fn rgba_from_u32(argb: u32) -> [f32; 4] {
    let r = ((argb >> 16) & 0xff) as f32 / 255.0;
    let g = ((argb >> 8) & 0xff) as f32 / 255.0;
    let b = (argb & 0xff) as f32 / 255.0;
    [r, g, b, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::OrbitCamera;
    use crate::scene::{DeskInput, OfficeSceneInput};
    use triage_engine3d::picking::raycast_pick;
    use triage_engine3d::transform::GlobalTransform;

    #[test]
    fn adding_and_removing_desk_leaks_zero_entities() {
        let mut world = OfficeWorld::default();
        let mut scene = OfficeSceneGraph::new();
        let baseline = scene.engine.world.len();

        world.apply_input(OfficeSceneInput {
            desks: vec![DeskInput {
                session_id: "s-temp".to_string(),
                label: "triage / temp".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: None,
                status_line: None,
                context_fill: 0.75,
                monitor_count: 2,
                active_subagents: vec!["sub-a".to_string(), "sub-b".to_string()],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.5,
                worker_y: 0.56,
                is_selected: true,
            }],
            ..Default::default()
        });
        scene.sync(&world, 0.016);
        assert!(scene.engine.world.len() > baseline);

        world.apply_input(OfficeSceneInput::default());
        scene.sync(&world, 0.016);
        assert_eq!(scene.engine.world.len(), baseline);
    }

    #[test]
    fn door_hinge_rotation_propagates_to_door_collider_and_children() {
        let mut world = OfficeWorld::default();
        let mut scene = OfficeSceneGraph::new();

        world.apply_input(OfficeSceneInput {
            door_open: true,
            ..Default::default()
        });
        for _ in 0..30 {
            world.step(0.05);
            scene.sync(&world, 0.05);
        }
        assert!(world.door_open_frac > 0.9);
        let door_global = scene
            .engine
            .world
            .get::<&GlobalTransform>(scene.door_hinge)
            .unwrap()
            .0;
        let transformed = door_global.transform_point3(Vec3::new(0.0, 1.0, 1.0));
        assert!(
            transformed.x > -7.0,
            "expected open door tip to swing inward (+X), got {transformed:?}"
        );
    }

    #[test]
    fn obb_raycast_picks_desks_waiting_worker_pets_and_props() {
        let mut world = OfficeWorld::default();
        let mut scene = OfficeSceneGraph::new();
        let cam = OrbitCamera::default();

        world.apply_input(OfficeSceneInput {
            show_ambient_life: true,
            desks: vec![DeskInput {
                session_id: "s-pick".to_string(),
                label: "pick".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::WaitingApproval,
                tool_kind: ToolKind::Execute,
                bubble_text: None,
                status_line: None,
                context_fill: 0.4,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.55,
                desk_y: 0.55,
                worker_x: 0.22,
                worker_y: 0.65,
                is_selected: false,
            }],
            ..Default::default()
        });
        scene.sync(&world, 0.016);
        let snaps = scene.engine.snapshot_pickables();

        let (wx, wy) = cam
            .project_point(Vec3::new(3.2, 2.34, -5.22), 1000.0, 700.0)
            .unwrap();
        assert_eq!(
            cam.hit_test_pickables(wx, wy, 1000.0, 700.0, &snaps)
                .as_deref(),
            Some(WHITEBOARD_HIT_ID)
        );

        let (dx, dy) = cam
            .project_point(
                world.desks[0].desk_world + Vec3::new(0.0, 0.6, 0.0),
                1000.0,
                700.0,
            )
            .unwrap();
        assert_eq!(
            cam.hit_test_pickables(dx, dy, 1000.0, 700.0, &snaps)
                .as_deref(),
            Some("s-pick")
        );

        let (cat_pos, _) = world.cat_world_position();
        let (cx, cy) = cam
            .project_point(cat_pos + Vec3::new(0.0, 0.2, 0.0), 1000.0, 700.0)
            .unwrap();
        assert_eq!(
            cam.hit_test_pickables(cx, cy, 1000.0, 700.0, &snaps)
                .as_deref(),
            Some(PET_CAT_HIT_ID)
        );

        assert_eq!(
            cam.hit_test_pickables(5.0, 5.0, 1000.0, 700.0, &snaps),
            None
        );

        // Hiding ambient life disables pet raycast picking cleanly.
        world.apply_input(OfficeSceneInput {
            show_ambient_life: false,
            ..Default::default()
        });
        scene.sync(&world, 0.016);
        let hidden_ray = cam.screen_to_ray(cx, cy, 1000.0, 700.0).unwrap();
        assert_ne!(
            raycast_pick(&scene.engine.world, &hidden_ray)
                .map(|h| h.id)
                .as_deref(),
            Some(PET_CAT_HIT_ID)
        );
    }

    #[test]
    fn hover_id_highlights_subtrees_and_clears() {
        use triage_engine3d::picking::HoverHighlight;

        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            desks: vec![DeskInput {
                session_id: "s-hover".to_string(),
                label: "triage / hover".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::Typing,
                tool_kind: ToolKind::Edit,
                bubble_text: None,
                status_line: None,
                context_fill: 0.4,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.5,
                desk_y: 0.5,
                worker_x: 0.5,
                worker_y: 0.56,
                is_selected: false,
            }],
            ..Default::default()
        });

        let mut scene = OfficeSceneGraph::new();
        scene.sync(&world, 0.016);

        scene.set_hovered_id(Some("s-hover"));
        assert_eq!(scene.hovered_id(), Some("s-hover"));
        let desk_rig = scene.desks.get("s-hover").unwrap();
        assert!(
            scene
                .engine
                .world
                .get::<&HoverHighlight>(desk_rig.worker.torso)
                .is_ok()
        );
        assert!(
            scene
                .engine
                .world
                .get::<&HoverHighlight>(desk_rig.monitors[0].screen)
                .is_ok()
        );

        scene.set_hovered_id(Some(WHITEBOARD_HIT_ID));
        assert!(
            scene
                .engine
                .world
                .get::<&HoverHighlight>(scene.desks.get("s-hover").unwrap().worker.torso)
                .is_err()
        );
        assert!(
            scene
                .engine
                .world
                .get::<&HoverHighlight>(scene.whiteboard.root)
                .is_ok()
        );

        scene.set_hovered_id(None);
        assert_eq!(scene.hovered_id(), None);
        assert!(
            scene
                .engine
                .world
                .get::<&HoverHighlight>(scene.whiteboard.root)
                .is_err()
        );
    }

    #[test]
    fn focus_target_for_id_returns_room_and_session_targets() {
        let mut world = OfficeWorld::default();
        world.apply_input(OfficeSceneInput {
            desks: vec![DeskInput {
                session_id: "s-focus".to_string(),
                label: "triage / focus".to_string(),
                agent_kind: Some("claude".to_string()),
                mood: WorkerMood::WaitingApproval,
                tool_kind: ToolKind::Execute,
                bubble_text: None,
                status_line: None,
                context_fill: 0.4,
                monitor_count: 1,
                active_subagents: vec![],
                desk_x: 0.65,
                desk_y: 0.50,
                worker_x: 0.25,
                worker_y: 0.65,
                is_selected: false,
            }],
            ..Default::default()
        });
        let mut scene = OfficeSceneGraph::new();
        scene.sync(&world, 0.016);

        let (wb_target, wb_dist) = scene
            .focus_target_for_id(&world, WHITEBOARD_HIT_ID)
            .expect("whiteboard focus");
        assert!(wb_target.z < -4.0 && wb_dist > 7.5);

        let (w_target, w_dist) = scene
            .focus_target_for_id(&world, "s-focus")
            .expect("waiting worker focus");
        assert!((w_target.x - world.desks[0].current_worker_world.x).abs() < 1e-4);
        assert!(w_dist > 7.5);

        assert!(scene.focus_target_for_id(&world, "unknown-id").is_none());
    }

    #[test]
    fn gltf_studio_totem_loads_with_texture_and_animates() {
        use triage_engine3d::animation::AnimationPlayer;

        let world = OfficeWorld::default();
        let mut scene = OfficeSceneGraph::new();
        let root = scene
            .totem_root
            .expect("embedded studio_totem.glb should load cleanly");
        assert!(
            scene.engine.assets.texture_count() >= 1,
            "expected decoded embedded PNG texture in AssetServer"
        );
        assert!(scene.engine.world.get::<&AnimationPlayer>(root).is_ok());

        for idx in 0..scene.engine.assets.mesh_count() {
            let mesh = scene
                .engine
                .assets
                .mesh(MeshHandle(idx))
                .expect("mesh exists");
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                let p0 = Vec3::from_array(v0.position);
                let p1 = Vec3::from_array(v1.position);
                let p2 = Vec3::from_array(v2.position);
                let cross = (p1 - p0).cross(p2 - p0);
                if cross.length_squared() < 1e-8 {
                    continue;
                }
                let avg_n = (Vec3::from_array(v0.normal)
                    + Vec3::from_array(v1.normal)
                    + Vec3::from_array(v2.normal))
                .normalize_or_zero();
                assert!(
                    cross.dot(avg_n) > 0.0,
                    "mesh {idx} has inward triangle winding"
                );
            }
        }

        for _ in 0..5 {
            scene.sync(&world, 0.1);
        }
        let player = scene.engine.world.get::<&AnimationPlayer>(root).unwrap();
        assert!(player.elapsed > 0.4);
    }
}
