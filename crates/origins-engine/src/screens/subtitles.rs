//! The cutscene movie (`cutscene.gfx`): the letterbox bars and the subtitle box. The movie's
//! `Cutscene.StartScene` puts the two bars over the top and bottom of the frame (their heights are
//! `(Stage.height - Stage.width / GUISystem.AspectRatio) / 2`, verified in the movie's bytecode), and
//! its `SubtitleBox` shows the attribute `Cutscene.SubtitleText`. The play view opens the movie when a
//! cutscene starts and closes it when the cutscene ends; the cutscene feeds it the text of its spoken
//! line (see `cutscene_play::CutscenePlay::subtitle`).
//!
//! The movie is not modal: it draws over the world and takes no input, so the cutscene's clicks and
//! Escape stay with the cutscene. It is a screen of its own, not one of the Escape menu's (the
//! `GameScreens` stack is modal).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use aurora::resman::ResMan;
use flash::avm::HostValue;
use viewer::gpu::Gpu;
use viewer::gui::{GuiRenderer, ImageSource};

use crate::gui_manager::{GuiManager, Requests};

/// The screen the movie is opened as (`gui_manager::screen_movie` takes it as the movie `cutscene`).
pub const SCREEN: &str = "Cutscene";
/// The attribute the subtitle box shows.
pub const SUBTITLE: &str = "Cutscene.SubtitleText";
/// The frame the movie is stepped by, as the other screens' (17 ms).
const FRAME_MS: u32 = 17;

/// Open the cutscene movie for a cutscene that starts, made in `slot` on the first one. A movie that
/// does not open is logged, and the cutscene plays without it.
pub fn open_for(slot: &mut Option<Subtitles>, rm: &Arc<ResMan>) {
    if slot.is_none() {
        match Subtitles::new(Arc::clone(rm)) {
            Ok(movie) => *slot = Some(movie),
            Err(e) => {
                eprintln!("error: no cutscene movie: {e:#}");
                return;
            }
        }
    }
    if let Some(movie) = slot.as_mut() {
        if let Err(e) = movie.open() {
            eprintln!("error: cutscene movie: {e:#}");
        }
    }
}

/// The cutscene movie on display, if one is open.
pub struct Subtitles {
    screens: GuiManager,
    open: bool,
}

impl Subtitles {
    /// The screen's stack. It loads the talk table, so it is made once and reused for every cutscene.
    pub fn new(rm: Arc<ResMan>) -> Result<Subtitles> {
        let requests = Rc::new(RefCell::new(Requests::default()));
        let screens = GuiManager::new(rm, &[], requests)?;
        Ok(Subtitles {
            screens,
            open: false,
        })
    }

    /// Open the movie for a cutscene that starts: its letterbox comes in. Open already is no change.
    pub fn open(&mut self) -> Result<()> {
        if self.open {
            return Ok(());
        }
        self.screens.push(SCREEN)?;
        // The root frame of the movie sets its scene class, and the scene starts after it
        self.screens.update(FRAME_MS);
        self.screens.restart_top_scene();
        self.open = true;
        Ok(())
    }

    /// Close the movie, as the cutscene ends. Closed already is no change.
    pub fn close(&mut self) {
        if self.open {
            while self.screens.hide_top() {}
            self.open = false;
        }
    }

    /// Show `text` in the subtitle box; an empty text shows none.
    pub fn set_text(&mut self, text: &str) {
        if self.open {
            self.screens
                .set_value(SUBTITLE, HostValue::String(text.into()));
        }
    }

    /// Step the movie by `ms` milliseconds and deliver its tokens (the subtitle text).
    pub fn update(&mut self, ms: u32) {
        if !self.open {
            return;
        }
        self.screens.apply_requests();
        self.screens.update(ms);
        self.screens.deliver_tokens();
    }

    /// Draw the movie over the frame.
    pub fn draw(
        &mut self,
        gui: &mut GuiRenderer,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        size: (u32, u32),
        images: &mut dyn ImageSource,
    ) {
        if self.open {
            self.screens.set_viewport(size);
            self.screens.fit_cutscene_bars(size);
            self.screens.draw(gui, gpu, target, size, images, None);
        }
    }
}
