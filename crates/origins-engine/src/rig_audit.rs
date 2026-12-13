//! Offscreen pose validation. Run once per area before rendering or advancing scripts.
use glam::Vec3;
use viewer::scene::{Animation, Scene};
pub fn check(anim: &Animation) -> Result<(), String> {
    let (mapped, total) = anim.coverage();
    if total != 0 && mapped == 0 {
        return Err("no matching tracks".into());
    }
    let mut prev: Option<Vec<Vec3>> = None;
    let frames = (anim.clip.duration * 30.).ceil().clamp(2., 600.) as usize;
    for frame in 0..=frames {
        let palette = anim.palette(anim.clip.duration * frame as f32 / (frames + 1) as f32);
        let mut positions = Vec::with_capacity(total);
        for (b, m) in palette.iter().enumerate() {
            let bind = glam::Mat4::from_cols_array(&anim.skeleton.inverse_bind[b]).inverse();
            let p = m.transform_point3(bind.w_axis.truncate());
            let n = &anim.skeleton.nodes[anim.skeleton.bone_nodes[b]];
            if !m.is_finite()
                || !p.is_finite()
                || m.determinant().abs() > 64.
                || p.distance(bind.w_axis.truncate()) > 12.
            {
                return Err(format!("extreme transform {} frame {frame}", n.name));
            }
            if prev.as_ref().is_some_and(|v| p.distance(v[b]) > 1.5) {
                return Err(format!("jump {} frame {frame}", n.name));
            }
            positions.push(p);
        }
        prev = Some(positions);
    }
    Ok(())
}
pub fn audit(scene: &Scene) {
    let mut errors = 0;
    let mut seen = std::collections::HashSet::new();
    for pose in &scene.poses {
        let a = &pose.animation;
        if !seen.insert(std::sync::Arc::as_ptr(a)) {
            continue;
        }
        if std::env::var_os("ORIGINS_RIG_NAMES").is_some() {
            eprintln!(
                "{} {:?}",
                a.clip.name,
                a.skeleton
                    .nodes
                    .iter()
                    .filter(|n| n.bone.is_some())
                    .map(|n| &n.name)
                    .collect::<Vec<_>>()
            )
        }
        if let Err(msg) = check(a) {
            eprintln!("rig {} {msg}", a.clip.name);
            errors += 1;
        }
    }
    eprintln!("rig audit {} animations, {errors} flagged", seen.len());
}
