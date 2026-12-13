// Near the camera but far from the world origin, computing clip z and w
// independently loses different low bits to cancellation. That noise changes
// depth order and contact shading as vertices move. In perspective z is
// close to w, so project their small difference and reuse the same w.
fn project_world(world: vec4<f32>) -> vec4<f32> {
    let vp = camera.view_proj;
    var clip = vp * world;
    let rows = transpose(vp);
    if (any(rows[3].xyz != vec3<f32>(0.0))) {
        clip.z = clip.w + dot(rows[2] - rows[3], world);
    }
    return clip;
}
