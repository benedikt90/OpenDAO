//! Renderer and loaders for Dragon Age: Origins models, rooms and skinned characters.
//!
//! The library holds the pieces the `viewer` binary and the `origins_engine` game binary share:
//! - [`assets`] decodes models, rooms and textures into a [`scene::Scene`] (see
//!   [`assets::SceneBuilder`], which loads a whole area in parallel),
//! - [`gpu`] uploads a scene and draws it, static or skinned, to a window or offscreen,
//! - [`window`] runs a [`window::Host`] with a fly camera, once per frame,
//! - [`camera`] is the Z-up camera.

pub mod assets;
pub mod bloom;
pub mod camera;
pub mod cloth;
mod contact;
pub mod dof;
mod fade_vision;
pub mod gamma;
pub mod gpu;
pub mod gui;
mod material_alpha;
pub mod metal;
mod mirror;
pub mod mem;
pub mod panel_blur;
pub mod particles;
pub mod picking;
pub mod profile;
mod refraction;
pub mod scene;
pub mod shadow;
pub mod sky;
pub mod terrain;
pub mod tree_mesh;
pub mod trees;
pub mod window;
pub mod wetness;
pub mod wind;
pub mod outdoors;
pub mod features;
