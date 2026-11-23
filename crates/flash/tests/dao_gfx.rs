//! Real-data tests for the Flash runtime, against a Dragon Age: Origins install.
//!
//! They are ignored by default. Set DAO_PATH to the game directory and run:
//!   cargo test -p flash --test dao_gfx -- --ignored --nocapture

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use aurora::dao::index_dao_with_names;
use aurora::filetype;
use aurora::resman::ResMan;
use flash::gfx::{Character, Movie};
use flash::movie::{Content, NoExternal, Player};
use flash::tess::{tessellate, tessellate_glyph, TessellatedShape};

fn game_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("DAO_PATH").expect("DAO_PATH must point at a Dragon Age: Origins install"),
    )
}

fn gfx_type() -> u16 {
    filetype::from_extension("gfx").expect("the gfx file type is known")
}

/// Parse a GFx resource, resolving its imports through the same resource manager.
fn load(rm: &ResMan, name: &str) -> Result<Movie, String> {
    let t = gfx_type();
    let data = rm
        .get(name, t)
        .map_err(|e| format!("reading {name}: {e}"))?;
    Movie::parse_with_resolver(&data, &mut |import: &str| rm.get(import, t).ok())
        .map_err(|e| format!("parsing {name}: {e}"))
}

#[derive(Default)]
struct Stats {
    shapes: usize,
    glyphs: usize,
    triangles: usize,
    failures: Vec<String>,
}

/// Check that a tessellation is well formed: whole triangles, in-range indices, finite vertices.
fn check_tessellation(result: &TessellatedShape, label: &str, stats: &mut Stats) {
    for batch in &result.batches {
        let vertex_count = batch.vertices.len();
        let ok = batch.indices.len() % 3 == 0
            && batch.uvs.len() == vertex_count
            && batch.indices.iter().all(|&i| (i as usize) < vertex_count)
            && batch
                .vertices
                .iter()
                .all(|v| v[0].is_finite() && v[1].is_finite());
        if !ok {
            stats
                .failures
                .push(format!("{label}: bad batch for style {}", batch.style));
        }
        stats.triangles += batch.indices.len() / 3;
    }
}

/// Tessellate every shape and glyph of a movie.
fn check_movie(movie: &Movie, stats: &mut Stats) {
    let mut ids: Vec<u16> = movie.characters.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        match &movie.characters[&id] {
            Character::Shape(shape) => {
                check_tessellation(&tessellate(shape), &format!("shape {id}"), stats);
                stats.shapes += 1;
            }
            Character::Font(font) => {
                for glyph in &font.glyphs {
                    check_tessellation(
                        &tessellate_glyph(glyph),
                        &format!("font {id} glyph {}", glyph.code),
                        stats,
                    );
                    stats.glyphs += 1;
                }
            }
            _ => {}
        }
    }
}

/// Check that every shape on the draw list is a shape character, and tessellates.
fn check_draw_list(player: &Player, stats: &mut Stats) -> usize {
    let items = player.draw_list();
    for item in &items {
        if let Content::Shape(id) = item.content {
            match player.movie().character(id) {
                Some(Character::Shape(shape)) => {
                    check_tessellation(&tessellate(shape), &format!("drawn shape {id}"), stats);
                }
                _ => stats
                    .failures
                    .push(format!("drawn shape {id} is not a shape")),
            }
        }
    }
    items.len()
}

#[test]
#[ignore = "needs DAO_PATH"]
fn mainmenu_runs_and_tessellates() {
    let (rm, _) = index_dao_with_names(&game_dir()).expect("indexing the install");
    let movie = load(&rm, "mainmenu").expect("loading mainmenu.gfx");

    let mut stats = Stats::default();
    check_movie(&movie, &mut stats);
    assert!(
        stats.failures.is_empty(),
        "tessellation failures: {:?}",
        stats.failures
    );

    let mut player = Player::new(movie, Box::new(NoExternal));
    for _ in 0..60 {
        player.advance_frame();
    }

    let mut draw_stats = Stats::default();
    let items = check_draw_list(&player, &mut draw_stats);
    assert!(items > 0, "the draw list is empty after 60 frames");
    assert!(
        draw_stats.failures.is_empty(),
        "drawn shapes: {:?}",
        draw_stats.failures
    );

    println!(
        "mainmenu: {items} draw items, {} shapes ({} triangles), {} glyphs, {} script errors",
        stats.shapes,
        stats.triangles,
        stats.glyphs,
        player.errors().len()
    );
    for error in player.errors().iter().take(5) {
        println!("  script error: {error}");
    }
}

struct Outcome {
    items: usize,
    script_errors: usize,
    tessellation_failures: usize,
    first_error: Option<String>,
    /// VM objects alive after the run: a rough sign that the scripts actually ran.
    objects: usize,
    /// Bytecode blocks and handlers run.
    actions: usize,
}

fn run_movie(rm: &ResMan, name: &str) -> Result<Outcome, String> {
    let movie = load(rm, name)?;
    let mut player = Player::new(movie, Box::new(NoExternal));
    for _ in 0..10 {
        player.advance_frame();
    }
    let mut stats = Stats::default();
    let items = check_draw_list(&player, &mut stats);
    Ok(Outcome {
        items,
        script_errors: player.errors().len(),
        tessellation_failures: stats.failures.len(),
        first_error: player.errors().first().cloned(),
        objects: player.vm().object_count(),
        actions: player.actions_run(),
    })
}

#[test]
#[ignore = "needs DAO_PATH"]
fn all_gfx_advance_ten_frames() {
    let (rm, names) = index_dao_with_names(&game_dir()).expect("indexing the install");
    let t = gfx_type();
    let mut gfx: Vec<String> = names
        .into_iter()
        .filter(|(_, type_id)| *type_id == t)
        .map(|(name, _)| name)
        .collect();
    gfx.sort();

    let (mut load_errors, mut panics, mut script_errors, mut tess_failures) = (0, 0, 0, 0);
    let mut movies_with_errors = 0;
    for name in &gfx {
        match catch_unwind(AssertUnwindSafe(|| run_movie(&rm, name))) {
            Ok(Ok(outcome)) => {
                script_errors += outcome.script_errors;
                tess_failures += outcome.tessellation_failures;
                if outcome.script_errors > 0 {
                    movies_with_errors += 1;
                }
                println!(
                    "OK    {name}: {} draw items, {} actions, {} VM objects, {} script errors{}",
                    outcome.items,
                    outcome.actions,
                    outcome.objects,
                    outcome.script_errors,
                    outcome
                        .first_error
                        .map_or(String::new(), |e| format!(" (first: {e})"))
                );
            }
            Ok(Err(error)) => {
                load_errors += 1;
                println!("LOAD  {name}: {error}");
            }
            Err(payload) => {
                panics += 1;
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                println!("PANIC {name}: {message}");
            }
        }
    }

    println!(
        "summary: {} gfx, {} load errors, {} panics, {} script errors in {} movies, {} tessellation failures",
        gfx.len(),
        load_errors,
        panics,
        script_errors,
        movies_with_errors,
        tess_failures
    );
    assert_eq!(panics, 0, "some movies panicked, see the output");
    assert_eq!(
        tess_failures, 0,
        "some shapes did not tessellate, see the output"
    );
}

/// Triangles and time per frame of the main menu's draw list, with cached tessellation.
/// Run in release: cargo test --release -p flash --test dao_gfx mainmenu_frame_cost -- --ignored --nocapture
#[test]
#[ignore = "needs DAO_PATH"]
fn mainmenu_frame_cost() {
    let (rm, _) = index_dao_with_names(&game_dir()).expect("indexing the install");
    let mut player = Player::new(
        load(&rm, "mainmenu").expect("loading mainmenu.gfx"),
        Box::new(NoExternal),
    );
    for _ in 0..60 {
        player.advance_frame();
    }

    let frames = 300;
    let mut triangles = 0usize;
    let mut tessellate_time = std::time::Duration::ZERO;
    let start = std::time::Instant::now();
    for _ in 0..frames {
        player.advance_frame();
        let items = player.draw_list();
        let t0 = std::time::Instant::now();
        triangles = items
            .iter()
            .flat_map(|item| player.tessellate(item))
            .map(|mesh| {
                mesh.batches
                    .iter()
                    .map(|b| b.indices.len() / 3)
                    .sum::<usize>()
            })
            .sum();
        tessellate_time += t0.elapsed();
    }
    let total = start.elapsed();
    println!(
        "mainmenu: {triangles} triangles per frame, {:.3} ms per frame ({:.3} ms tessellating)",
        total.as_secs_f64() * 1000.0 / frames as f64,
        tessellate_time.as_secs_f64() * 1000.0 / frames as f64
    );
    assert!(
        triangles < 100_000,
        "too many triangles per frame: {triangles}"
    );
}
