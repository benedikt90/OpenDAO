//! Controlled, reproducible GPU illustration of the conversation focus pull.
use super::{FocusPull, DEFAULT_TALK_DOF};
use glam::{Mat4, Vec3};
use image::{Rgba, RgbaImage};
use viewer::camera::Camera;
use viewer::gpu::{headless, Renderer, OFFSCREEN_FORMAT};
use viewer::scene::{
    Draw, Scene, Surface, Texture, Vertex, WaterParams, DEFAULT_FALLOFF, DEFAULT_REFLECTION,
};

fn subject(x: f32, y: f32, half: f32, texture: usize) -> Draw {
    let vertex = |y, z, u, v| Vertex {
        position: [x, y, z],
        uv0: [u, v],
        ..Vertex::default()
    };
    Draw {
        transform: Mat4::IDENTITY,
        vertices: vec![
            vertex(y + half, -half, 0.0, 1.0),
            vertex(y - half, -half, 1.0, 1.0),
            vertex(y - half, half, 1.0, 0.0),
            vertex(y + half, half, 0.0, 0.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        diffuse: texture,
        lightmap: None,
        normal: None,
        specular: None,
        relief: None,
        emissive: None,
        lit: false,
        material: "focus-study".into(),
        influences: None,
        cutout: false,
        fade: false,
        keep_near: false,
        plant_wind: [0.0; 4],
        terrain: false,
        terrain_blend: None,
        surface: Surface::Opaque,
        water: WaterParams::default(),
        eye: [0.0; 4],
        falloff: DEFAULT_FALLOFF,
        reflection: DEFAULT_REFLECTION,
        cast_shadow: false,
        receive_shadow: false,
    }
}

fn pattern(name: &str, warm: bool) -> Texture {
    let mut rgba = Vec::new();
    for y in 0..1024_i32 {
        for x in 0..1024_i32 {
            let radius = ((x - 512).pow(2) + (y - 512).pow(2)) as f32;
            let ring = (radius.sqrt() as i32 / 64) % 2 == 0;
            let checker = (x / 96 + y / 96) % 2 == 0;
            let rgb = if radius < 384.0_f32.powi(2) && ring {
                [246, 244, 219]
            } else if checker {
                if warm {
                    [218, 91, 54]
                } else {
                    [36, 137, 175]
                }
            } else if warm {
                [65, 27, 31]
            } else {
                [18, 45, 65]
            };
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    Texture {
        name: name.into(),
        width: 1024,
        height: 1024,
        rgba,
        compressed: None,
    }
}

// The main-view renderer draws the actual depth-of-field passes; read back its color target.
fn frame(
    gpu: &viewer::gpu::Gpu,
    renderer: &Renderer,
    scene: &viewer::gpu::GpuScene,
    camera: &Camera,
    focus: f32,
) -> RgbaImage {
    let (width, height) = (2560, 1440);
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = |label, format, usage| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let color = texture(
        "focus study",
        OFFSCREEN_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth = texture(
        "focus depth",
        wgpu::TextureFormat::Depth32Float,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    renderer.set_dof(Some(viewer::dof::DofParams {
        focus,
        focal_radius: DEFAULT_TALK_DOF[1],
        near_fade: DEFAULT_TALK_DOF[2],
        far_fade: DEFAULT_TALK_DOF[3],
        max_blur: DEFAULT_TALK_DOF[4],
        size: (width, height),
    }));
    renderer.draw(
        gpu,
        scene,
        &color.create_view(&Default::default()),
        &depth.create_view(&Default::default()),
        camera.view_proj(width as f32 / height as f32),
        (width, height),
    );
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("focus readback"),
        size: (width * height * 4) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &color,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
        },
        size,
    );
    gpu.queue.submit(Some(encoder.finish()));
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |v| {
        tx.send(v).unwrap();
    });
    gpu.device.poll(wgpu::PollType::wait()).unwrap();
    rx.recv().unwrap().unwrap();
    let bytes = slice.get_mapped_range().to_vec();
    buffer.unmap();
    RgbaImage::from_raw(width, height, bytes).unwrap()
}

fn label(image: &mut RgbaImage, x: u32, y: u32, text: &str) {
    fn glyph(c: char) -> [u8; 7] {
        match c {
            '0' => [14, 17, 19, 21, 25, 17, 14],
            '1' => [4, 12, 4, 4, 4, 4, 14],
            '2' => [14, 17, 1, 2, 4, 8, 31],
            '5' => [31, 16, 30, 1, 1, 17, 14],
            'C' => [14, 17, 16, 16, 16, 17, 14],
            'D' => [30, 17, 17, 17, 17, 17, 30],
            'E' => [31, 16, 16, 30, 16, 16, 31],
            'F' => [31, 16, 16, 30, 16, 16, 16],
            'L' => [16, 16, 16, 16, 16, 16, 31],
            'N' => [17, 25, 21, 19, 17, 17, 17],
            'O' => [14, 17, 17, 17, 17, 17, 14],
            'P' => [30, 17, 17, 30, 16, 16, 16],
            'R' => [30, 17, 17, 30, 20, 18, 17],
            'S' => [15, 16, 16, 14, 1, 1, 30],
            'T' => [31, 4, 4, 4, 4, 4, 4],
            'U' => [17, 17, 17, 17, 17, 17, 14],
            '.' => [0, 0, 0, 0, 0, 12, 12],
            _ => [0; 7],
        }
    }
    for (i, c) in text.chars().enumerate() {
        for (row, bits) in glyph(c).iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) != 0 {
                    for dy in 0..8 {
                        for dx in 0..8 {
                            let px = x + i as u32 * 48 + col * 8 + dx;
                            let py = y + row as u32 * 8 + dy;
                            if px < image.width() && py < image.height() {
                                image.put_pixel(px, py, Rgba([224, 232, 235, 255]));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires a graphics device; exports the controlled focus study"]
fn export_focus_pull_study() {
    let gpu = headless().expect("graphics device");
    viewer::gamma::set_frame_buffer_effects(true);
    let renderer = Renderer::new(&gpu, OFFSCREEN_FORMAT);
    let textures = vec![pattern("near", true), pattern("far", false)];
    let scene = Scene::new(
        textures,
        vec![subject(-2.0, 0.5, 0.5, 0), subject(2.0, -1.4, 1.4, 1)],
    );
    let scene = renderer.upload(&gpu, &scene);
    let camera = Camera::orbit(Vec3::ZERO, 0.0, 0.0, 4.0, 8.0);
    let mut pull = FocusPull::default();
    let start = pull.update(2.0, 0.0);
    let middle = pull.update(6.0, 0.55);
    let end = pull.update(6.0, 1.65);
    let mut sheet = RgbaImage::from_pixel(7680, 1600, Rgba([17, 25, 34, 255]));
    label(&mut sheet, 64, 4, "CONTROLLED FOCUS PULL");
    for (i, (name, focus)) in [("0.00 S", start), ("0.55 S", middle), ("2.20 S", end)]
        .into_iter()
        .enumerate()
    {
        let image = frame(&gpu, &renderer, &scene, &camera, focus);
        let file = [
            "focus-pull-start.png",
            "focus-pull-middle.png",
            "focus-pull-end.png",
        ][i];
        image
            .save(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../showcase")
                    .join(file),
            )
            .unwrap();
        image::imageops::replace(&mut sheet, &image, (i * 2560) as i64, 64);
        label(&mut sheet, (i * 2560 + 64) as u32, 1520, name);
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../showcase/focus-pull-study.png");
    sheet.save(path).unwrap();
    eprintln!("focus study distances: {start:.2}, {middle:.2}, {end:.2} m");
}
