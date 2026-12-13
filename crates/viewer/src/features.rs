//! Startup-only opt-ins. A numeric environment override wins over the config.
use std::sync::atomic::{AtomicBool, Ordering};
macro_rules! switches {
 ($($id:ident => $key:literal),+ $(,)?)=>{
 $(pub static $id: Switch=Switch(AtomicBool::new(false));)+
 pub const ALL:&[(&str,&str,&Switch)]=&[$(($key,concat!("ORIGINS_",stringify!($id)),&$id)),+];
 };
}
pub struct Switch(AtomicBool);
impl Switch {
    #[inline]
    pub fn on(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
switches! {
 FOOT_IK=>"VideoOptions.FootIK",
 FOOT_LOCK=>"VideoOptions.FootLock",
 INERTIALIZATION=>"VideoOptions.Inertialization",
 AIM_PREVIEW=>"GameOptions.AimPreview",
 COMMAND_QUEUE=>"GameOptions.CommandQueue",
 PLANT_TRANSMISSION=>"VideoOptions.PlantTransmission",
 BRUSH_PLANTS=>"VideoOptions.BrushPlants",
 STEP_RIPPLES=>"VideoOptions.StepRipples",
 FOOTPRINTS=>"VideoOptions.Footprints",
 ROOM_SOUND=>"AudioOptions.RoomSound",
 OCCLUSION=>"AudioOptions.Occlusion",
 STEP_FOLEY=>"AudioOptions.StepFoley",
 GTAO=>"VideoOptions.GTAO",
 SUN_SHAFTS=>"VideoOptions.SunShafts",
 HDR_TONE=>"VideoOptions.HDRTone",
 MULTISCALE_BLOOM=>"VideoOptions.MultiscaleBloom",
 HEIGHT_BLEND=>"VideoOptions.HeightBlend",
 SURFACE_AGE=>"VideoOptions.SurfaceAge",
 SOFT_PARTICLES=>"VideoOptions.SoftParticles",
}
pub fn configure(low: bool, read: impl Fn(&str) -> bool) {
    for &(name, env, switch) in ALL {
        let enabled = match std::env::var(env).as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => read(name),
        };
        switch.0.store(
            enabled && !(low && name.starts_with("VideoOptions.")),
            Ordering::Relaxed,
        );
    }
}
