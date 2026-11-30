//! The new game flow: the character creation screen (`chargen.gfx`) and the hero it makes.
//!
//! The start menu's New Game sends `LoadModule` (see `guibackend`). With Awakening installed the
//! game first asks which campaign (`newgame.gfx`), then opens `chargen.gfx`. This module is the
//! game side of that screen: it answers the values the movie reads, takes the choices from the
//! `GUICharGen.*` messages and, when the screen ends (`GUICharGen.CharGenEnd`), makes the hero:
//! the origin's blueprint (`background_defaults`) with the chosen race, gender and look.
//!
//! Verified in the movie's bytecode: the messages and their arguments, the values it reads, and
//! that the origin is the row `race * 1000 + class * 100 + background` of `background_defaults`.
//! Guessed (the engine's side is not decoded): which values the engine publishes for the sliders
//! and the groups, what the engine does with `Paperdoll.*`, and the hero's other state (stats,
//! abilities and talents are not applied).

use dragonage::det::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use aurora::filetype;
use aurora::gda::Table;
use aurora::resman::ResMan;
use dragonage::campaign::Campaign;
use dragonage::chargen::{self, Choices, Lists, Look, Origin};
use dragonage::creature::{AppearanceData, Creature};
use dragonage::events::EventType;
use dragonage::morph::{self, MorphConfig, MorphTarget};
use dragonage::save_snapshot::HeroLook;
use dragonage::script::funcs_m2da::TwoDaRegistry;
use dragonage::world::World;
use flash::avm::HostValue;
use nwscript::ObjectId;

use crate::gui_manager::{trace_enabled, GuiManager};
use crate::portrait;

/// The movie of the character creation screen.
const CHARGEN: &str = "chargen";

/// The talk table strings of the slider groups and sliders (verified by text: the install's
/// `core_en-us.tlk` has them in this order, 374691 "Preset" to 374758 "Voice"). Which string goes
/// with which group is a guess from the order of the strings.
const GROUPS: [(u32, bool); 10] = [
    (374691, true),  // Preset
    (374692, true),  // Skin
    (374704, true),  // Hair
    (374708, true),  // Eyebrows (the colour only, pass 641)
    (374712, true),  // Eyes
    (374721, false), // Nose
    (374731, false), // Mouth
    (374736, false), // Jaw / Cheeks
    (374746, false), // Neck / Ears
    (374758, true),  // Voice (SOUNDSET_GROUP of the movie is 9)
];

/// The kinds of slider that change the look. The others of the real screen (the eye, nose, mouth, jaw and neck
/// shapes, the eyebrow style and stubble strength, the make-up and tattoos) move morph targets or blend tint masks
/// the port does not apply: their sliders are not there, and a group with none is greyed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Head,
    Hair,
    HairColor,
    Skin,
    Eyes,
    Beard,
    /// The eyebrow and stubble colour.
    Brow,
    /// How much of a shape group of the preset's targets the head takes (an index of [`SHAPES`]).
    Shape(usize),
    /// A slider of the movie the port draws nothing from yet (an index of [`EXTRAS`]): its value is kept on the hero
    /// (`World::set_look_slider`), for the morph and tint work to read.
    Extra(usize),
    /// A make-up slider (pass 732): eye shadow, blush, lips, each its colour then its intensity (`Look::makeup`).
    Makeup(usize),
    /// The tattoo's mask, colour and intensity (`Look::tattoo`).
    Tattoo(usize),
    /// The eyebrow style (`Look::brow_style`).
    BrowStyle,
}

/// The sliders of the movie that no morph target or tint mask of the port is driven by (pass 731): (group, label talk
/// table string, only for a bearded race). The labels are the install's (374693 to 374735, "Skin Complexion" to
/// "Overbite / Underbite"); which group a slider is on is the order of the strings (GUESSED, as the groups are). Each
/// runs 0 to 4 from 2, like the shape sliders, and its value is kept on the hero as `APPEARANCE_SLIDER_<label>`.
const EXTRAS: [(u32, u32, bool); 36] = [
    (1, 374693, false), // Skin Complexion
    (1, 374695, false), // Blush Color
    (1, 374696, false), // Blush Intensity
    (1, 374697, false), // Lip Color
    (1, 374698, false), // Lip Intensity
    (1, 374699, false), // Eye Shadow Color
    (1, 374700, false), // Eye Shadow Intensity
    (1, 374701, false), // Tattoo
    (1, 374702, false), // Tattoo Color
    (1, 374703, false), // Tattoo Intensity
    (3, 374708, false), // Eyebrows (the style)
    (3, 374709, true),  // Stubble (the strength)
    (4, 374714, false), // Eye Size
    (4, 374715, false), // Eyes Wide / Narrow
    (4, 374716, false), // Eye Spacing
    (4, 374717, false), // Eye Height
    (4, 374720, false), // Brow Height
    (5, 374723, false), // Nose Size
    (5, 374724, false), // Nose Depth
    (5, 374725, false), // Nose Height
    (5, 374726, false), // Nostril Width
    (5, 374727, false), // Bridge Depth
    (5, 374728, false), // Bridge Width
    (5, 374729, false), // Tip Width
    (5, 374730, false), // Tip Depth
    (6, 374732, false), // Mouth Height
    (6, 374733, false), // Lip Size
    (6, 374735, false), // Overbite / Underbite
    // Pass 746: the Jaw / Cheeks and Neck / Ears groups' other sliders
    (7, 374739, false), // Cheekbone Width
    (7, 374740, false), // Cheek Shallow / Full
    (7, 374741, false), // Cheekbone Height
    (7, 374742, false), // Chin Height
    (7, 374743, false), // Chin Depth
    (7, 374744, false), // Chin Width
    (7, 374745, false), // Jaw Width
    (8, 374747, false), // Ear Height
];

/// The mesh group of the morph targets each extra slider drives (pass 738, GUESSED): (label, group). The sliders that share a
/// group take its targets in this order (`chargen::extra_target`). The stubble strength and the skin complexion scale
/// face parameters (`scale_face_parameter`), not targets.
const EXTRA_TARGETS: [(u32, &str); 24] = [
    (374714, "EYE"), // Eye Size
    (374715, "EYE"), // Eyes Wide / Narrow
    (374716, "EYE"), // Eye Spacing
    (374717, "EYE"), // Eye Height
    (374720, "EYE"), // Brow Height
    (374723, "NOS"), // Nose Size
    (374724, "NOS"), // Nose Depth
    (374725, "NOS"), // Nose Height
    (374726, "NOS"), // Nostril Width
    (374727, "NOS"), // Bridge Depth
    (374728, "NOS"), // Bridge Width
    (374729, "NOS"), // Tip Width
    (374730, "NOS"), // Tip Depth
    (374732, "MTH"), // Mouth Height
    (374733, "MTH"), // Lip Size
    (374735, "MTH"), // Overbite / Underbite
    (374739, "CHK"), // Cheekbone Width
    (374740, "CHK"), // Cheek Shallow / Full
    (374741, "CHK"), // Cheekbone Height
    (374742, "JAW"), // Chin Height
    (374743, "JAW"), // Chin Depth
    (374744, "JAW"), // Chin Width
    (374745, "JAW"), // Jaw Width
    (374747, "EAR"), // Ear Height
];

/// The stubble strength slider's label (`EXTRAS`).
const STUBBLE_LABEL: u32 = 374709;

/// The skin complexion slider's label (`EXTRAS`).
const COMPLEXION_LABEL: u32 = 374693;

/// Scale the facial-hair weights of the face nodes by the stubble slider `value` (0 to 4, 2 the preset's own).
fn scale_stubble(nodes: &mut [MorphTarget], value: usize) {
    scale_face_parameter(nodes, "g_vFacialHairWeights", value);
}

/// Scale the face nodes' shader parameter `parameter` by a slider `value` (0 to 4, 2 the preset's own).
fn scale_face_parameter(nodes: &mut [MorphTarget], parameter: &str, value: usize) {
    for node in nodes.iter_mut().filter(|n| n.name.starts_with("FaceM1")) {
        for (name, rows) in &mut node.parameters {
            if name.eq_ignore_ascii_case(parameter) {
                for weight in rows.iter_mut().flatten() {
                    *weight *= value as f32 / SHAPE_START as f32;
                }
            }
        }
    }
}

/// The shape sliders (pass 653): the mesh group of the preset's targets (the middle of `UH_NOS_11a_0`), the group of the
/// screen and the label's talk table string. GUESSED, all of it: the exe's sliders are not decoded, so each one scales
/// the weights the preset gives its group (index 0 to 4 is 0 to 2 times, 2 the preset's own); the mouth, ear and neck ones are pass 663's.
const SHAPES: [(&str, u32, u32); 8] = [
    ("EYE", 4, 374713), // Eye Shape
    ("BRW", 4, 374719), // Brow Depth
    ("NOS", 5, 374722), // Nose Shape
    ("JAW", 7, 374737), // Cheekbone Depth
    ("CHK", 7, 374738), // Cheek Width
    // Pass 663: the install's presets name 101 mouth, 61 ear and 26 neck targets (`dump_preset_target_groups`)
    ("MTH", 6, 374734), // Mouth Width
    ("EAR", 8, 374748), // Ear Size
    ("NEC", 8, 374749), // Neck Thickness
];
/// A shape slider's own position, and its top.
const SHAPE_START: usize = 2;
const SHAPE_MAX: usize = 4;

/// What the shape nodes were made for: the race and gender, the preset, the hair and beard (the parts), the sliders.
type ShapeKey = (
    (u32, u32),
    usize,
    usize,
    usize,
    [usize; SHAPES.len()],
    usize,
    Vec<usize>,
);

struct Slider {
    kind: Kind,
    group: u32,
    /// The talk table string of the label.
    label: u32,
    max: usize,
    /// The value the slider starts at.
    start: usize,
}

/// What the finished screen made.
pub struct Finish {
    pub choices: Choices,
    /// The origin row. None when the install has no row for the choices (Awakening has no
    /// origins): the hero is then the player blueprint, and the campaign's entry area is played.
    pub origin: Option<Origin>,
    /// The hero's appearance, for the paperdoll and the hero's model.
    pub hero: Creature,
    pub module: String,
    pub creation_exit: i32,
    pub imported_save: Option<Box<dragonage::save_session::Restore>>,
    /// The world the creation ran in (the module is loaded in it), and the hero object in it. The
    /// game starts in this world, so the hero keeps the attributes the creation script gave it.
    pub world: World,
    pub hero_id: ObjectId,
}

impl Finish {
    /// The hero's look as a save holds it: the head the creation chose (its parts and tints, as a `MORP`),
    /// the gender and the race. The save writes it back, so a load of the save draws the same head.
    pub fn hero_look(&self) -> HeroLook {
        let head_morph = if let Some(import) = self
            .imported_save
            .as_ref()
            .filter(|s| !s.hero.head_morph.is_empty())
        {
            import.hero.head_morph.clone()
        } else {
            self.hero
                .appearance_data
                .as_ref()
                .filter(|d| !d.head_parts.is_empty())
                .and_then(|d| morph::write_head(&d.head_parts, &d.head_tints, &d.head_nodes).ok())
                .unwrap_or_default()
        };
        HeroLook {
            head_morph,
            gender: Some(self.choices.gender.max(1)),
            race: Some(self.choices.race),
        }
    }
}

impl NewGame {
    /// The head targets' prefix of this race and gender (`UH`, from the first preset's targets): the brow shapes' names start with it.
    fn brow_prefix(&self) -> String {
        let look = chargen::Look::default();
        chargen::preset_of(&self.rm, &self.lists, &look)
            .and_then(|p| {
                p.targets
                    .iter()
                    .find_map(|(n, _)| n.split('_').next().map(str::to_owned))
            })
            .unwrap_or_else(|| "UH".to_owned())
    }

    /// The eyebrow shapes the install has for this head (see [`chargen::brow_shapes`]).
    fn brow_shapes(&self) -> Vec<u32> {
        chargen::brow_shapes(&self.rm, &self.brow_prefix())
    }

    /// The creation's world. It is taken by [`NewGame::finish`], after which there is none.
    fn world(&mut self) -> &mut World {
        self.world
            .as_mut()
            .expect("the creation world is taken when the creation finishes")
    }
}

pub struct NewGame {
    rm: Arc<ResMan>,
    registry: TwoDaRegistry,
    config: MorphConfig,
    /// The module being started (`single player` or `DAO_PRC_EP_1`).
    pub module: String,
    pub choices: Choices,
    lists: Lists,
    sliders: Vec<Slider>,
    /// The shape sliders' positions, and the head they made (a key of the look, so a frame that changes none keeps it).
    shape: [usize; SHAPES.len()],
    /// The extra sliders' positions, by the label of [`EXTRAS`].
    extras: Vec<(u32, usize)>,
    shape_nodes: Option<(ShapeKey, Vec<MorphTarget>)>,
    /// The race and the gender the sliders were published for.
    published: (u32, u32),
    /// The creation's world: the module of the campaign is loaded in it, and the hero is made in it
    /// and given its race, class and attributes by `sys_chargen` (see [`NewGame::rebuild_hero`]).
    world: Option<World>,
    /// The hero object of `world`, once the race, class and background are known.
    hero: Option<ObjectId>,
    /// Inputs to the ability lists already published to this creator screen.
    chain_key: Option<(i32, Vec<i32>)>,
    /// The number of members each chain list had when it was last published.
    chain_counts: HashMap<&'static str, usize>,
    /// The saved heroes the import scene lists (the hero files, see `saveload::read_hero_files`).
    heroes: Vec<Choices>,
    /// The Origins saves the import scene lists after the hero files: the save's `.das` and its slot row.
    saves: Vec<(
        std::path::PathBuf,
        dragonage::screens_backend::saveload::SlotView,
    )>,
    /// The Origins hero picked from a save: its stats, gear and plot flags go onto the hero at the finish
    /// (`World::import_origins_hero`).
    import: Option<Box<dragonage::save_session::Restore>>,
    /// The look of an imported hero, applied to the sliders once they are published for its race and gender.
    pending_look: Option<Look>,
}

impl NewGame {
    pub fn new(
        rm: Arc<ResMan>,
        names: &[(String, u16)],
        module: &str,
        campaign: &Campaign,
    ) -> NewGame {
        let config = filetype::from_extension("xml")
            .and_then(|xml| rm.get("chargenmorphcfg", xml).ok())
            .and_then(|data| MorphConfig::parse(&String::from_utf8_lossy(&data)).ok())
            .unwrap_or_default();
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(names);
        if let Err(e) = world.load_module(campaign) {
            eprintln!("warning: new game: loading {}: {e:#}", campaign.uid);
        }
        NewGame {
            registry: TwoDaRegistry::for_names(names),
            rm,
            config,
            module: module.to_string(),
            choices: Choices::default(),
            lists: Lists::default(),
            sliders: Vec::new(),
            shape: [SHAPE_START; SHAPES.len()],
            extras: Vec::new(),
            shape_nodes: None,
            published: (0, 0),
            world: Some(world),
            hero: None,
            chain_key: None,
            chain_counts: HashMap::default(),
            heroes: Vec::new(),
            saves: Vec::new(),
            import: None,
            pending_look: None,
        }
    }

    /// The table `name` (a GDA name or prefix) of the install.
    fn table(&mut self, name: &str) -> Option<Rc<Table>> {
        self.registry.merged(&self.rm, name)
    }

    /// Give the screens the values the creation screen reads while it starts (its lists are built
    /// by its first frames). Call before `GuiManager::push("chargen")`.
    pub fn start(&mut self, screens: &mut GuiManager) {
        self.chain_key = None;
        screens.set_default(
            "Client.CurrentModuleName",
            HostValue::String(self.module.as_str().into()),
        );
        // `GUICharGen.CharCreatorRunning` stays unset: the movie shows "Done" and goes on to the review
        // when it is true, and shows "Quick Play" (which starts the game) when it is not. It is the
        // toolset's character creator that sets it (a guess from the name).
        // The first page offers "Import Character" only when a hero was saved (GUESSED: the original's own rule is
        // unread); its button is disabled by the movie while `SaveLoad.HeroList` has no member.
        self.heroes = dragonage::screens_backend::saveload::read_hero_files(
            &dragonage::screens_backend::saveload::saves_folder(),
        );
        self.saves = dragonage::screens_backend::saveload::import_saves();
        screens.set_default(
            "GUICharGen.ImportEnabled",
            HostValue::Number(if self.heroes.is_empty() && self.saves.is_empty() {
                0.0
            } else {
                1.0
            }),
        );
        for (name, value) in self.hero_list_values(screens) {
            screens.set_default(&name, value);
        }
        // The Quick Play dialog's picker starts at the current difficulty (Normal unless changed)
        screens.set_default(
            "ClientOptions.GameOptions.DifficultyLevel",
            HostValue::Number(f64::from(chargen::DIFFICULTY_NORMAL)),
        );
        for (i, (label, enabled)) in GROUPS.iter().enumerate() {
            let name = screens.talk_text(*label).unwrap_or_default();
            screens.set_default(
                &format!("GUICharGen.AppearanceSliderGroups.{i}"),
                HostValue::Number(i as f64),
            );
            screens.set_default(
                &format!("GUICharGen.AppearanceSliderGroups.{i}.Name"),
                HostValue::String(name.into()),
            );
            screens.set_default(
                &format!("GUICharGen.AppearanceSliderGroups.{i}.Enabled"),
                HostValue::Number(if *enabled { 1.0 } else { 0.0 }),
            );
        }
    }

    /// Play the voice tests the screen asked for (`GUI.TestSoundSet`): the sound requests of the creation's world go
    /// to the audio, if there is one. Nothing is applied when none was asked, so the audio's per-frame work (music,
    /// ambient) is not run for a world that has no area.
    pub fn play_voice_tests(&mut self, audio: &mut Option<crate::audio::AppAudio>) {
        let (Some(world), Some(audio)) = (self.world.as_mut(), audio.as_mut()) else {
            return;
        };
        let requests = world.take_sound_requests();
        if !requests.is_empty() {
            audio.apply(requests, world);
        }
    }

    /// Handle what the screen sent since the last call, and read the sliders. Returns the hero when
    /// the screen has ended its creation.
    pub fn update(&mut self, screens: &mut GuiManager) -> Option<Finish> {
        let mut finished = None;
        for message in screens.take_messages(CHARGEN) {
            if trace_enabled() {
                eprintln!("chargen: {} {:?}", message.name, message.args);
            }
            let number = |i: usize| {
                message
                    .args
                    .get(i)
                    .and_then(|a| a.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            let arg = |i: usize| number(i) as u32;
            match message.name.as_str() {
                // (creature, old choice, new choice, update the appearance)
                "GUICharGen.CharGenSelectGender" => self.choices.gender = arg(2),
                "GUICharGen.CharGenSelectRace" => {
                    self.choices.race = arg(2);
                    self.rebuild_hero();
                }
                "GUICharGen.CharGenSelectClass" => {
                    self.choices.class = arg(2);
                    self.rebuild_hero();
                }
                "GUICharGen.CharGenSelectBackground" => {
                    self.choices.background = arg(2);
                    if !self.module.eq_ignore_ascii_case(chargen::MODULE_AWAKENING) {
                        self.rebuild_hero();
                    }
                }
                "GUICharGen.CharGenSelectSpecialization" => self.choices.specialization = arg(1),
                // (creature, old set, the sound set's name, ...): the name is the voice's `SoundSet`
                "GUICharGen.CharGenSelectAppearanceAndSoundSet" => {
                    self.choices.voice = message.args.get(2).cloned().unwrap_or_default()
                }
                // The voice page: a voice button sends `GUI.SetSoundSet <set>` and then tests it with HELLO; the page's
                // test button goes through the other types in turn (`GUI.TestSoundSet <type>`, a type of `ss_types`).
                // The set is the one the selection message names too; it is set at once so the test speaks with it.
                "GUI.SetSoundSet" => {
                    self.choices.voice = message.args.first().cloned().unwrap_or_default();
                    let (hero, voice) = (self.ensure_hero(), self.choices.voice.clone());
                    self.world().set_voice_set(hero, &voice);
                }
                "GUI.TestSoundSet" => {
                    let hero = self.ensure_hero();
                    self.world().queue_sound_set(hero, number(0) as i32, 1.0);
                }
                // (creature, attribute, signed points: 1 spends one, -1 takes one back)
                "GUICharGen.CharGenAssignAttribute" => {
                    self.assign_attribute(number(1) as i32, number(2) as i32)
                }
                // The movie recalculates highlight and button state from its remaining points
                // when it receives the chain rows again, even for unmodified abilities.
                "GameModeController.FindAbilityChains" => {
                    screens.refresh_observers(CHARGEN, "CharGenCreature.Stats.");
                }
                // (creature, signed ability ID, 0). A negative ID refunds the purchase.
                "GUICharGen.CharGenAssignAbility" => {
                    if let Some(hero) = self.hero {
                        self.world().assign_chargen_ability(hero, number(1) as i32, false);
                    }
                }
                "GUICharGen.CharGenSelectName" => {
                    if let HostValue::String(name) =
                        screens.value_of(CHARGEN, "GUICharGen.TempCharName")
                    {
                        self.choices.name = name.to_string();
                    }
                }
                // The review page's Save button: the choices go to a hero file (GUESSED place and form, see
                // `saveload::save_hero_file`); the name is the one the name page held
                "GUICharGen.CharGenSaveInfo" => {
                    let saves = dragonage::screens_backend::saveload::saves_folder();
                    match dragonage::screens_backend::saveload::save_hero_file(
                        &saves,
                        &self.choices,
                    ) {
                        Ok(path) => println!("hero saved: {}", path.display()),
                        Err(e) => eprintln!("error: saving the hero: {e}"),
                    }
                }
                // The import scene (`HeroImportScene`) asks for the saved heroes when it opens, and sends the picked
                // hero's index (`ImportHero <hero> <save>`: the save index is 0 for a hero file)
                "SaveLoad.RefreshHeroesForImport" => {
                    self.heroes = dragonage::screens_backend::saveload::read_hero_files(
                        &dragonage::screens_backend::saveload::saves_folder(),
                    );
                    self.saves = dragonage::screens_backend::saveload::import_saves();
                    for (name, value) in self.hero_list_values(screens) {
                        screens.set_value_of(CHARGEN, &name, value);
                    }
                }
                // The two indices are (hero, save) by the movie's push order; the save index is 0 here, so the
                // larger of them is the hero's
                "GUICharGen.ImportHero" => self.import_hero(screens, arg(0).max(arg(1)) as usize),
                "GUICharGen.CharGenEnd" => finished = Some(arg(2) as i32),
                other => portrait_message(other, &message.args),
            }
        }
        self.publish_stats(screens);
        self.publish(screens);
        if let Some(look) = self.pending_look.take() {
            self.apply_look(screens, look);
        }
        self.read_sliders(screens);
        self.publish_attributes(screens);
        self.publish_chains(screens);
        self.show_paperdoll(screens);
        if let Some(creation_exit) = finished {
            return self.finish(screens, creation_exit);
        }
        None
    }

    /// The saved heroes as the import scene's list reads them: `SaveLoad.HeroList.<i>` with `.Name`, `.Level`, `.ClassID`
    /// and the texts of `.Gender`, `.Race`, `.Class`, `.Background` (what `HeroImportScene.UpdateSaveSelection` shows).
    /// The token's value lists the names, so it changes with the members. A hero file holds the creation's choices,
    /// so its level is 1.
    fn hero_list_values(&mut self, screens: &GuiManager) -> Vec<(String, HostValue)> {
        let text = |s: String| HostValue::String(s.into());
        let names: Vec<String> = self
            .heroes
            .iter()
            .map(|h| h.name.clone())
            .chain(self.saves.iter().map(|(_, v)| v.name.clone()))
            .collect();
        let mut values = vec![(
            dragonage::screens_backend::saveload::HERO_LIST.to_string(),
            text(names.join(",")),
        )];
        let (races, classes, backgrounds) = (
            self.table("race_base"),
            self.table("cla_data"),
            self.table("backgrounds"),
        );
        let name_of = |table: &Option<Rc<Table>>, id: u32, column: &str| {
            table
                .as_deref()
                .and_then(|t| t.find_row("ID", &id.to_string()))
                .and_then(|row| screens.talk_text(row.int(column) as u32))
                .unwrap_or_default()
        };
        for (i, hero) in self.heroes.iter().enumerate() {
            let member = format!("{}.{i}", dragonage::screens_backend::saveload::HERO_LIST);
            let gender = if hero.gender == chargen::GENDER_FEMALE {
                244352
            } else {
                244351
            };
            values.push((member.clone(), HostValue::Number(i as f64)));
            values.push((format!("{member}.Name"), text(hero.name.clone())));
            values.push((format!("{member}.Level"), HostValue::Number(1.0)));
            values.push((
                format!("{member}.ClassID"),
                HostValue::Number(f64::from(hero.class)),
            ));
            values.push((
                format!("{member}.Gender"),
                text(screens.talk_text(gender).unwrap_or_default()),
            ));
            values.push((
                format!("{member}.Race"),
                text(name_of(&races, hero.race, "Name")),
            ));
            values.push((
                format!("{member}.Class"),
                text(name_of(&classes, hero.class, "NameStrRef")),
            ));
            values.push((
                format!("{member}.Background"),
                text(name_of(&backgrounds, hero.background, "NameStrRef")),
            ));
        }
        // A save's row knows its name, level and class from the `.met`; its gender, race and background are read
        // from the save only when it is picked, so those texts stay empty
        for (n, (_, view)) in self.saves.iter().enumerate() {
            let i = self.heroes.len() + n;
            let member = format!("{}.{i}", dragonage::screens_backend::saveload::HERO_LIST);
            values.push((member.clone(), HostValue::Number(i as f64)));
            values.push((format!("{member}.Name"), text(view.name.clone())));
            values.push((
                format!("{member}.Level"),
                HostValue::Number(f64::from(view.level)),
            ));
            values.push((
                format!("{member}.ClassID"),
                HostValue::Number(f64::from(view.class)),
            ));
            values.push((
                format!("{member}.Class"),
                text(name_of(&classes, view.class, "NameStrRef")),
            ));
            for field in ["Gender", "Race", "Background"] {
                values.push((format!("{member}.{field}"), text(String::new())));
            }
        }
        values
    }

    /// Hero `index` of the import list becomes the creation's choices (name, gender, race, class, background, voice and
    /// look); the movie goes on to the review page. The sliders are made again for the hero's race and gender, and
    /// the look goes on them once they exist ([`NewGame::apply_look`]).
    fn import_hero(&mut self, screens: &mut GuiManager, index: usize) {
        if index >= self.heroes.len() {
            return self.import_save(screens, index - self.heroes.len());
        }
        self.import = None;
        let Some(hero) = self.heroes.get(index).cloned() else {
            eprintln!("warning: import: no saved hero {index}");
            return;
        };
        println!("hero imported: {:?}", hero.name);
        screens.set_value_of(
            CHARGEN,
            "GUICharGen.TempCharName",
            HostValue::String(hero.name.as_str().into()),
        );
        self.published = (0, 0);
        self.pending_look = Some(hero.look.clone());
        self.choices = Choices {
            look: Look::default(),
            ..hero
        };
        self.rebuild_hero();
        if !self.choices.voice.is_empty() {
            let (hero, voice) = (self.ensure_hero(), self.choices.voice.clone());
            self.world().set_voice_set(hero, &voice);
        }
    }

    /// Save `index` of the import list is the Warden of Awakening: its race, gender, class, background and name become
    /// the creation's choices and its head becomes the paperdoll's ([`NewGame::hero`]). The frontend
    /// applies the saved stats, gear and plots during Awakening's opening. Stats 27 and 37 give the
    /// class and background that `publish_stats` reads.
    fn import_save(&mut self, screens: &mut GuiManager, index: usize) {
        let Some((path, _)) = self.saves.get(index).cloned() else {
            eprintln!("warning: import: no saved game {index}");
            return;
        };
        let restore = match dragonage::save_snapshot::read_slot(&path)
            .map_err(|e| e.to_string())
            .and_then(|(bytes, _)| dragonage::das::parse(&bytes).map_err(|e| e.to_string()))
            .and_then(|root| {
                dragonage::save_session::restore_from_tree(&root).map_err(|e| e.to_string())
            }) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("warning: import: {}: {e}", path.display());
                return;
            }
        };
        let stat = |id: i32| {
            restore
                .hero
                .stats
                .iter()
                .find(|s| s.0 == id)
                .map_or(0, |s| s.1 as u32)
        };
        let name = restore.hero.name.clone().unwrap_or_default();
        println!(
            "hero imported from {}: {name:?} level {}",
            path.display(),
            stat(15)
        );
        screens.set_value_of(
            CHARGEN,
            "GUICharGen.TempCharName",
            HostValue::String(name.as_str().into()),
        );
        self.published = (0, 0);
        self.pending_look = None;
        self.choices = Choices {
            gender: restore.hero.gender.unwrap_or(1),
            race: restore.hero.race.unwrap_or(1),
            class: stat(27),
            background: stat(37),
            name,
            ..Choices::default()
        };
        self.import = Some(Box::new(restore));
        self.rebuild_hero();
    }

    /// Put `look` on the sliders (their values, and the choices the next read takes from them). The shape and extra
    /// sliders keep their start: a hero file holds only the look's indices.
    fn apply_look(&mut self, screens: &mut GuiManager, look: Look) {
        for (n, slider) in self.sliders.iter().enumerate() {
            let value = match slider.kind {
                Kind::Head => look.head,
                Kind::Hair => look.hair,
                Kind::HairColor => look.hair_color,
                Kind::Skin => look.skin,
                Kind::Eyes => look.eyes,
                Kind::Beard => look.beard,
                Kind::Brow => look.brow,
                Kind::Makeup(m) => look.makeup[m],
                Kind::Tattoo(t) => look.tattoo[t],
                Kind::BrowStyle => look.brow_style,
                Kind::Shape(_) | Kind::Extra(_) => slider.start,
            };
            screens.set_value_of(
                CHARGEN,
                &format!("GUICharGen.AppearanceSliders.{n}.Value"),
                HostValue::Number(value.min(slider.max) as f64),
            );
        }
        self.choices.look = look;
    }

    /// The creature's stats the screens read, under the two tokens that stand for it
    /// (`CharGenCreature` and `GUI.SelectedChar`). Verified in the movie: `BackgroundDefaultsIndex`
    /// reads `<token>.Stats.Race`, `<token>.Attributes.27.Total` (the class) and
    /// `<token>.Attributes.37.Total` (the background). The gender is a guess for `GetGender`.
    fn publish_stats(&self, screens: &mut GuiManager) {
        let c = &self.choices;
        for token in ["CharGenCreature", "GUI.SelectedChar"] {
            for (name, value) in [
                ("Stats.Race", c.race),
                ("Stats.Gender", c.gender),
                ("Attributes.27.Total", c.class),
                ("Attributes.37.Total", c.background),
            ] {
                screens.set_value_of(
                    CHARGEN,
                    &format!("{token}.{name}"),
                    HostValue::Number(f64::from(value)),
                );
            }
        }
    }

    /// Make the hero object of the creation, of the origin's blueprint (the player's blueprint
    /// while there is no origin, as in Awakening), with the race and class the choices give. The
    /// creation script gives the hero its race and class bases, and its attribute pool. Called when
    /// the race, the class or the background changes, so the creation starts again from the origin.
    fn rebuild_hero(&mut self) {
        let (race, class) = (self.choices.race, self.choices.class);
        if race == 0 || class == 0 {
            return;
        }
        self.chain_key = None;
        let template = self
            .origin()
            .map_or_else(|| "default_player".to_string(), |o| o.template);
        let hero = match self.hero.filter(|&h| self.world().object(h).is_some()) {
            Some(hero) => hero,
            None => self.world().create_fake_pc(),
        };
        self.hero = Some(hero);
        self.world().set_creature_blueprint(hero, &template);
        self.world().set_player_class(hero, class as i32, 1);
        self.world().set_creature_race(hero, race as i32);
        if self.module.eq_ignore_ascii_case(chargen::MODULE_AWAKENING) && self.import.is_none() {
            self.world()
                .awakening_creation_select(hero, EventType::CHARGEN_SELECT_RACE, race);
            self.world()
                .awakening_creation_select(hero, EventType::CHARGEN_SELECT_CLASS, class);
        } else {
            self.world()
                .chargen_event(hero, EventType::CHARGEN_SELECT_RACE, &[0, race as i32]);
            self.world()
                .chargen_event(hero, EventType::CHARGEN_SELECT_CLASS, &[0, class as i32]);
        }
        // The background selection loads the origin's template (the origin's gear) over the clothes the class gave
        if let Some(origin) = self.origin() {
            self.world().select_origin_background(hero, &origin);
        }
        // The class's own abilities (`StartingAbility1` and 2 of cla_data) are the prerequisites of its talents
        self.world().grant_class_abilities(hero, class);
        // The class script sets the health and mana bases to 1 and 0 here (not understood yet), which
        // leaves a warrior with 1 health. The class row's derived values (BaseHealth, BaseManaStamina)
        // stand instead (a guess; the script's writes are open).
        self.world().clear_class_derived_bases(hero);
    }

    /// The hero object, made from the choices so far if the creation has not made it yet.
    fn ensure_hero(&mut self) -> ObjectId {
        if self.hero.is_none() {
            self.rebuild_hero();
        }
        match self.hero {
            Some(hero) => hero,
            None => {
                // No race or class chosen (the screen ended early): the player blueprint as it is
                let hero = self.world().create_fake_pc();
                self.world().set_creature_blueprint(hero, "default_player");
                self.hero = Some(hero);
                hero
            }
        }
    }

    /// Spend or take back attribute points, as the Attributes screen does: the creation script
    /// moves the points between the pool and the attribute (`sys_chargen`, event 50).
    fn assign_attribute(&mut self, attribute: i32, points: i32) {
        if let Some(hero) = self.hero {
            self.world().chargen_event(
                hero,
                EventType::CHARGEN_ASSIGN_ATTRIBUTES,
                &[attribute, points],
            );
            self.chain_key = None;
        }
    }

    /// Publish the hero's attributes and pools for the Attributes, Skills and Talents screens, as
    /// `CharGenCreature.Attributes.<id>.Total` (the value the screens read; the modifiers are zero
    /// here, as the hero has no equipment yet).
    fn publish_attributes(&mut self, screens: &mut GuiManager) {
        let Some(hero) = self.hero else {
            return;
        };
        let ids = [
            1,
            2,
            3,
            4,
            5,
            6,
            chargen::POOL_ATTRIBUTES,
            chargen::POOL_SKILLS,
            chargen::POOL_TALENTS,
            chargen::POOL_SPECIALIZATION,
        ];
        for id in ids.into_iter().chain([dragonage::rules::tables::LEVEL]) {
            let base = self.world().creature_property(hero, id, 2);
            let total = self.world().creature_property(hero, id, 1);
            for token in ["CharGenCreature", "GUI.SelectedChar"] {
                screens.set_value_of(
                    CHARGEN,
                    &format!("{token}.Attributes.{id}.Base"),
                    HostValue::Number(f64::from(base)),
                );
                screens.set_value_of(
                    CHARGEN,
                    &format!("{token}.Attributes.{id}.Total"),
                    HostValue::Number(f64::from(total)),
                );
                screens.set_value_of(
                    CHARGEN,
                    &format!("{token}.Attributes.{id}.Modifier"),
                    HostValue::Number(f64::from(total - base)),
                );
            }
        }
    }

    /// Publish the Skills, Talents and Spells lists (`CharGenCreature.Stats.<list>`, the chains the engine's
    /// `FindAbilityChains` gives the screens), for the hero's class and abilities (see `screens::chains`).
    fn publish_chains(&mut self, screens: &mut GuiManager) {
        let class = self.choices.class as i32;
        let owned = match self.hero {
            Some(hero) => self.world().creature_ability_list(hero),
            None => Vec::new(),
        };
        if self
            .chain_key
            .as_ref()
            .is_some_and(|(previous_class, previous_owned)| {
                *previous_class == class && *previous_owned == owned
            })
            && matches!(
                screens.value_of(CHARGEN, "CharGenCreature.Stats.SkillChains.0.ID"),
                HostValue::Number(_)
            )
        {
            return;
        }
        let learner = self.hero;
        let lists = crate::screens::chains::ability_chains(
            self.world(),
            "CharGenCreature",
            class,
            &owned,
            // the creator's races (human, elf, dwarf) are all humanoid
            true,
            learner,
            |id| screens.talk_text(id),
        );
        self.chain_key = Some((class, owned));
        for list in lists {
            let stale = self
                .chain_counts
                .insert(list.list, list.ids.len())
                .unwrap_or(0);
            for (name, value) in list.values {
                screens.set_value_of(CHARGEN, &name, value);
            }
            for i in list.ids.len()..stale {
                screens
                    .remove_value_of(CHARGEN, &format!("CharGenCreature.Stats.{}.{i}", list.list));
            }
        }
    }

    /// Publish the sliders once the race and the gender are known (and again when they change).
    fn publish(&mut self, screens: &mut GuiManager) {
        let key = (self.choices.race, self.choices.gender);
        if key.0 == 0 || key.1 == 0 || key == self.published {
            return;
        }
        self.published = key;
        self.lists = Lists::new(&self.config, key.0, key.1).existing(&self.rm);
        self.choices.look = chargen::preset_look(&self.rm, &self.lists, 0);
        let stale = self.sliders.len();
        self.sliders.clear();
        let brow_shapes = self.brow_shapes().len();
        let lists = &self.lists;
        let mut add = |kind: Kind, group: u32, label: u32, len: usize| {
            if len > 1 {
                self.sliders.push(Slider {
                    kind,
                    group,
                    label,
                    max: len - 1,
                    start: 0,
                });
            }
        };
        add(Kind::Head, 0, 374691, lists.heads.len());
        add(Kind::Skin, 1, 374694, lists.skin_colors.len());
        // Pass 732: make-up and tattoo. A make-up list is none then three intensities of each colour; a colour slider has
        // the colours and none, the intensity slider three steps. The labels are the screen's (374695 to 374703).
        for (n, (list, (colour, level))) in lists
            .makeup
            .iter()
            .zip([(374699, 374700), (374695, 374696), (374697, 374698)])
            .enumerate()
        {
            add(Kind::Makeup(2 * n), 1, colour, list.len() / 3 + 1);
            add(Kind::Makeup(2 * n + 1), 1, level, 3);
        }
        add(Kind::Tattoo(0), 1, 374701, lists.tattoos.len() + 1);
        add(Kind::Tattoo(1), 1, 374702, lists.tattoo_colors.len());
        add(Kind::Tattoo(2), 1, 374703, 3);
        add(Kind::Hair, 2, 374704, lists.hairs.len());
        // A bearded race has the beard (index 0 is none) and its colour is the hair's: "Hair / Beard Color"
        add(Kind::Beard, 2, 374705, lists.beards.len());
        let hair_color_label = if lists.beards.len() > 1 {
            374706
        } else {
            374707
        };
        add(
            Kind::HairColor,
            2,
            hair_color_label,
            lists.hair_colors.len(),
        );
        // The eyebrows' (and the male's stubble) colour; the style and the stubble's strength are morph targets
        let brow_label = if lists.beards.len() > 1 {
            374710
        } else {
            374711
        };
        add(Kind::Brow, 3, brow_label, lists.brow_colors.len());
        // The eyebrow style: the preset's own, then each brow shape the install has for the head's targets
        add(Kind::BrowStyle, 3, 374708, brow_shapes + 1);
        add(Kind::Eyes, 4, 374718, lists.eye_colors.len());
        self.shape = [SHAPE_START; SHAPES.len()];
        if !lists.heads.is_empty() {
            for (n, &(_, group, label)) in SHAPES.iter().enumerate() {
                self.sliders.push(Slider {
                    kind: Kind::Shape(n),
                    group,
                    label,
                    max: SHAPE_MAX,
                    start: SHAPE_START,
                });
            }
        }
        // The sliders that drive nothing the port draws still keep a value (the stubble only for a bearded race)
        self.extras.clear();
        for (n, &(group, label, bearded)) in EXTRAS.iter().enumerate() {
            // ponytail: a label pass 732 made a real slider (make-up, tattoo, eyebrow style) is not added twice
            if (bearded && lists.beards.len() <= 1) || self.sliders.iter().any(|s| s.label == label)
            {
                continue;
            }
            self.sliders.push(Slider {
                kind: Kind::Extra(n),
                group,
                label,
                max: SHAPE_MAX,
                start: SHAPE_START,
            });
            self.extras.push((label, SHAPE_START));
        }
        for (n, slider) in self.sliders.iter().enumerate() {
            let prefix = format!("GUICharGen.AppearanceSliders.{n}");
            let name = screens.talk_text(slider.label).unwrap_or_default();
            // The list counts its members by the entries `<list>.<n>` themselves
            screens.set_value_of(CHARGEN, &prefix, HostValue::Number(n as f64));
            screens.set_value_of(
                CHARGEN,
                &format!("{prefix}.Group"),
                HostValue::Number(f64::from(slider.group)),
            );
            screens.set_value_of(
                CHARGEN,
                &format!("{prefix}.Name"),
                HostValue::String(name.into()),
            );
            screens.set_value_of(
                CHARGEN,
                &format!("{prefix}.Value"),
                HostValue::Number(slider.start as f64),
            );
            screens.set_value_of(CHARGEN, &format!("{prefix}.Min"), HostValue::Number(0.0));
            screens.set_value_of(
                CHARGEN,
                &format!("{prefix}.Max"),
                HostValue::Number(slider.max as f64),
            );
            screens.set_value_of(
                CHARGEN,
                &format!("{prefix}.Integral"),
                HostValue::Number(1.0),
            );
        }
        // A group with a slider is on (the nose and the jaw have the shape sliders now, pass 653)
        for (i, (_, enabled)) in GROUPS.iter().enumerate() {
            let on = *enabled || self.sliders.iter().any(|s| s.group as usize == i);
            screens.set_value_of(
                CHARGEN,
                &format!("GUICharGen.AppearanceSliderGroups.{i}.Enabled"),
                HostValue::Number(if on { 1.0 } else { 0.0 }),
            );
        }
        for n in self.sliders.len()..stale {
            screens.remove_value_of(CHARGEN, &format!("GUICharGen.AppearanceSliders.{n}"));
            for field in ["Group", "Name", "Value", "Min", "Max", "Integral"] {
                screens.remove_value_of(
                    CHARGEN,
                    &format!("GUICharGen.AppearanceSliders.{n}.{field}"),
                );
            }
        }
        self.apply_look(screens, self.choices.look.clone());
    }

    /// The look the sliders stand for.
    fn read_sliders(&mut self, screens: &mut GuiManager) {
        if let Some((n, slider)) = self
            .sliders
            .iter()
            .enumerate()
            .find(|(_, s)| matches!(s.kind, Kind::Head))
        {
            if let HostValue::Number(value) =
                screens.value_of(CHARGEN, &format!("GUICharGen.AppearanceSliders.{n}.Value"))
            {
                let head = (value.round().max(0.0) as usize).min(slider.max);
                if head != self.choices.look.head {
                    self.apply_look(screens, chargen::preset_look(&self.rm, &self.lists, head));
                }
            }
        }
        for (n, slider) in self.sliders.iter().enumerate() {
            let HostValue::Number(value) =
                screens.value_of(CHARGEN, &format!("GUICharGen.AppearanceSliders.{n}.Value"))
            else {
                continue;
            };
            let index = (value.round().max(0.0) as usize).min(slider.max);
            let look = &mut self.choices.look;
            match slider.kind {
                Kind::Head => look.head = index,
                Kind::Hair => look.hair = index,
                Kind::HairColor => look.hair_color = index,
                Kind::Skin => look.skin = index,
                Kind::Eyes => look.eyes = index,
                Kind::Beard => look.beard = index,
                Kind::Brow => look.brow = index,
                Kind::Shape(n) => self.shape[n] = index,
                Kind::Extra(n) => {
                    let label = EXTRAS[n].1;
                    if let Some(entry) = self.extras.iter_mut().find(|(l, _)| *l == label) {
                        entry.1 = index;
                    }
                }
                Kind::Makeup(n) => look.makeup[n] = index,
                Kind::Tattoo(n) => look.tattoo[n] = index,
                Kind::BrowStyle => look.brow_style = index,
            }
        }
    }

    /// Show the hero the choices make as the 3D paperdoll, and its head render as the screen's
    /// portrait (the engine's side of `Paperdoll.*`, see `portrait.rs`).
    fn show_paperdoll(&mut self, screens: &mut GuiManager) {
        if !screens.has_screen(CHARGEN) {
            portrait::set_paperdoll(None);
            return;
        }
        let origin = self.origin();
        if let Ok(hero) = self.hero(origin.as_ref()) {
            portrait::set_paperdoll(Some(hero));
        }
        if portrait::has_picture(portrait::CHARGEN_PORTRAIT) {
            // The Appearance screen reads the picture of `Paperdoll.PaperCreature`, the Attributes
            // screen the one of `CharGenCreature`
            for token in ["Paperdoll.PaperCreature", "CharGenCreature"] {
                screens.set_value_of(
                    CHARGEN,
                    &format!("{token}.Portrait"),
                    HostValue::String(portrait::CHARGEN_PORTRAIT.into()),
                );
            }
        }
    }

    /// The origin the choices lead to, if they name one.
    pub fn origin(&mut self) -> Option<Origin> {
        // Awakening has no origins: an imported Warden's background would otherwise name an Origins start area
        if self.module.eq_ignore_ascii_case(chargen::MODULE_AWAKENING) {
            return None;
        }
        let table = self.table("background_defaults")?;
        chargen::origin(&table, &self.choices)
    }

    fn finish(&mut self, screens: &mut GuiManager, creation_exit: i32) -> Option<Finish> {
        let origin = self.origin();
        if origin.is_none() && !self.module.eq_ignore_ascii_case(chargen::MODULE_AWAKENING) {
            eprintln!(
                "warning: new game: no origin row for {:?}, using the player blueprint",
                self.choices
            );
        }
        if self.choices.name.is_empty() {
            let id = origin.as_ref().map_or(0, |o| {
                if self.choices.gender == chargen::GENDER_FEMALE {
                    o.name_female
                } else {
                    o.name_male
                }
            });
            self.choices.name = screens.talk_text(id).unwrap_or_else(|| "Hero".to_string());
        }
        // The hero of the creation world gets its name, voice set and the origin's ability (the
        // ability as AddAbility gives it; its id is the origin row's `Ability`)
        let hero_id = self.ensure_hero();
        // The sliders that move nothing yet keep their values on the hero
        self.read_sliders(screens);
        for (label, value) in self.extras.clone() {
            self.world().set_look_slider(hero_id, label, value as i32);
        }
        if !self.choices.voice.is_empty() {
            let voice = self.choices.voice.clone();
            self.world().set_voice_set(hero_id, &voice);
        }
        // The class's script gives its starting gear and abilities (the mage's staff and robe, the Wizard's
        // abilities); the origin's ability follows (the script gives it too, the grant is idempotent)
        let class = self.choices.class;
        self.world().run_class_script(hero_id, class);
        if let Some(o) = origin.as_ref() {
            self.world().grant_ability(hero_id, o.ability);
        }
        let name = self.choices.name.clone();
        if let Some(object) = self.world().object_mut(hero_id) {
            object.name = name;
        }
        match self.hero(origin.as_ref()) {
            Ok(hero) => {
                portrait::set_paperdoll(None);
                portrait::set_hero(hero.clone());
                let world = self.world.take()?;
                Some(Finish {
                    choices: self.choices.clone(),
                    origin,
                    hero,
                    module: self.module.clone(),
                    creation_exit,
                    imported_save: self.import.take(),
                    world,
                    hero_id,
                })
            }
            Err(e) => {
                eprintln!("warning: new game: {e:#}");
                None
            }
        }
    }

    /// The hero: the origin's blueprint, with the race, the gender and the look of the choices.
    pub fn hero(&mut self, origin: Option<&Origin>) -> Result<Creature> {
        let template = origin.map_or("default_player", |o| o.template.as_str());
        let mut hero = crate::area_scene::blueprint_creature(&self.rm, template)
            .ok_or_else(|| anyhow!("no blueprint {template}"))?;
        let races = self.table("race_base");
        // The creator starts with a human preview before the player commits to a race.
        let race = match self.choices.race {
            0 => chargen::RACE_HUMAN,
            race => race,
        };
        let gender = self.choices.gender.max(chargen::GENDER_MALE);
        let data = hero.appearance_data.get_or_insert_with(|| AppearanceData {
            appearance_type: None,
            gender: None,
            head_morph: String::new(),
            part_variations: Vec::new(),
            head_parts: Vec::new(),
            head_tints: Vec::new(),
            head_nodes: Vec::new(),
        });
        data.gender = Some(gender);
        if let Some(appearance) = races
            .as_deref()
            .and_then(|t| chargen::appearance_of_race(t, race))
        {
            data.appearance_type = Some(appearance);
        }
        data.head_morph.clear();
        data.head_nodes.clear();
        let lists = Lists::new(&self.config, race, gender).existing(&self.rm);
        let default_look;
        let look = if self.published == (race, gender) {
            &self.choices.look
        } else {
            default_look = chargen::preset_look(&self.rm, &lists, 0);
            &default_look
        };
        let (parts, tints) = chargen::head_of(&self.rm, &lists, look);
        data.head_parts = parts;
        data.head_tints = tints;
        // The preset's shape targets with the shape sliders' scales (see `SHAPES`), made again only when one input moved
        let key = (
            (race, gender),
            look.head,
            look.hair,
            look.beard,
            self.shape,
            look.brow_style,
            self.extras.iter().map(|e| e.1).collect(),
        );
        if self.shape_nodes.as_ref().map(|(k, _)| k) != Some(&key) {
            let mut targets = chargen::preset_of(&self.rm, &lists, look)
                .map(|p| p.targets)
                .unwrap_or_default();
            // Pass 732: a chosen eyebrow style replaces the preset's brow targets with that one shape
            if look.brow_style > 0 {
                let prefix = targets
                    .iter()
                    .find(|(n, _)| {
                        n.split('_')
                            .nth(1)
                            .is_some_and(|g| g.eq_ignore_ascii_case("BRW"))
                    })
                    .and_then(|(n, _)| n.split('_').next())
                    .map(str::to_owned);
                if let (Some(prefix), Some(&shape)) = (
                    prefix,
                    chargen::brow_shapes(&self.rm, &self.brow_prefix()).get(look.brow_style - 1),
                ) {
                    targets.retain(|(n, _)| {
                        !n.split('_')
                            .nth(1)
                            .is_some_and(|g| g.eq_ignore_ascii_case("BRW"))
                    });
                    targets.push((format!("{prefix}_BRW_{shape:02}a_0"), 1.0));
                }
            }
            for (name, weight) in &mut targets {
                let group = name.split('_').nth(1).unwrap_or_default();
                if let Some(n) = SHAPES.iter().position(|s| s.0.eq_ignore_ascii_case(group)) {
                    *weight *= self.shape[n] as f32 / SHAPE_START as f32;
                }
            }
            // Pass 738: the extra sliders' targets (eye, nose and mouth), added to the preset's
            let prefix = self.brow_prefix();
            for (n, &(label, group)) in EXTRA_TARGETS.iter().enumerate() {
                let of = EXTRA_TARGETS.iter().filter(|e| e.1 == group).count();
                let slot = EXTRA_TARGETS[..n].iter().filter(|e| e.1 == group).count();
                let value = self
                    .extras
                    .iter()
                    .find(|e| e.0 == label)
                    .map_or(SHAPE_START, |e| e.1);
                let numbers = chargen::group_shapes(&self.rm, &prefix, group);
                if let Some((number, weight)) = chargen::extra_target(&numbers, slot, of, value) {
                    targets.push((format!("{prefix}_{group}_{number:02}a_0"), weight));
                }
            }
            let mut nodes =
                crate::creature_model::preset_shape_nodes(&self.rm, &data.head_parts, &targets);
            if !data.head_parts.is_empty() {
                if let Err(error) =
                    chargen::apply_preset_materials(&self.rm, &lists, look, &mut nodes)
                {
                    eprintln!("chargen: could not apply head preset materials: {error}");
                }
            }
            self.shape_nodes = Some((key, nodes));
        }
        data.head_nodes = self
            .shape_nodes
            .as_ref()
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        // An imported Warden keeps the head its save holds, not the sliders', and is drawn in the gear the save wears
        if let Some(import) = &self.import {
            if !import.hero.equipped.is_empty() {
                hero.equipped = import
                    .hero
                    .equipped
                    .iter()
                    .map(
                        |(slot, template, droppable)| dragonage::creature::EquippedItem {
                            slot: *slot,
                            template_resref: template.clone(),
                            stealable: false,
                            droppable: *droppable != 0,
                            material: None,
                            set_number: -1,
                        },
                    )
                    .collect();
            }
            if !import.hero.head_morph.is_empty() {
                dragonage::save_session::apply_head_morph(data, &import.hero.head_morph);
            }
        }
        // Pass 738 (GUESSED): the stubble strength scales the face's facial-hair weights (the shader's
        // `g_vFacialHairWeights`, which `face_texel` blends the stubble layer by): 0 none, 2 the preset's, 4 twice
        if let Some(&(_, value)) = self.extras.iter().find(|e| e.0 == STUBBLE_LABEL) {
            scale_stubble(&mut data.head_nodes, value);
        }
        // Pass 739 (GUESSED): the skin complexion scales the face's age blend (`mml_fAgeBlendWeight`, the weights of the
        // age map `face_texel` lays over the skin: smooth at 0, the preset's own at 2, weathered at 4)
        if let Some(&(_, value)) = self.extras.iter().find(|e| e.0 == COMPLEXION_LABEL) {
            scale_face_parameter(&mut data.head_nodes, "mml_fAgeBlendWeight", value);
        }
        Ok(hero)
    }
}

/// The look of a hero a blueprint made (the harness's `start AREA BLUEPRINT`; no creation ran): the first head, hair and
/// colours of the race's lists (`Look::default`, the creation's first frame), as the `MORP` a save holds. The blueprint's own
/// `HeadMorph` is empty, so the save held no head at all: the original's portrait ring of the hero was empty and its
/// character screen drew nothing and then crashed it (pass 735).
pub fn blueprint_look(rm: &ResMan, race: u32, gender: u32) -> HeroLook {
    let config = filetype::from_extension("xml")
        .and_then(|xml| rm.get("chargenmorphcfg", xml).ok())
        .and_then(|data| MorphConfig::parse(&String::from_utf8_lossy(&data)).ok())
        .unwrap_or_default();
    let lists = Lists::new(&config, race, gender).existing(rm);
    let look = chargen::preset_look(rm, &lists, 0);
    let (parts, tints) = chargen::head_of(rm, &lists, &look);
    HeroLook {
        head_morph: if parts.is_empty() {
            Vec::new()
        } else {
            let mut nodes = chargen::preset_of(rm, &lists, &look)
                .map(|p| crate::creature_model::preset_shape_nodes(rm, &parts, &p.targets))
                .unwrap_or_default();
            let _ = chargen::apply_preset_materials(rm, &lists, &look, &mut nodes);
            morph::write_head(&parts, &tints, &nodes).unwrap_or_default()
        },
        gender: Some(gender),
        race: Some(race),
    }
}

/// The origin whose blueprint is `blueprint` (the harness's `start` names the blueprint, not the origin):
/// the `background_defaults` row whose `Template` it is, the one of race `race` when given (else the first).
/// Returns the origin with its race and class (`ID` = race * 1000 + class * 100 + background).
pub fn origin_of_blueprint(
    rm: &ResMan,
    names: &[(String, u16)],
    blueprint: &str,
    race: Option<u32>,
) -> Option<(Origin, u32, u32)> {
    let mut registry = TwoDaRegistry::for_names(names);
    let table = registry.merged(rm, "background_defaults")?;
    let template = format!("{blueprint}.utc");
    let mut first = None;
    for i in 0..table.row_count() {
        let Some(row) = table.row(i) else { continue };
        let id = row.int("ID");
        if id <= 0 || row.string("Template") != template {
            continue;
        }
        let choices = Choices {
            race: (id / 1000) as u32,
            class: ((id % 1000) / 100) as u32,
            background: (id % 100) as u32,
            ..Choices::default()
        };
        let Some(origin) = chargen::origin(&table, &choices) else {
            continue;
        };
        if race.is_none_or(|wanted| wanted == choices.race) {
            return Some((origin, choices.race, choices.class));
        }
        first.get_or_insert((origin, choices.race, choices.class));
    }
    first
}

/// The creation's world for an origin, the way the new game makes its hero (`World::make_origin_hero`):
/// the campaign's module loaded, the hero of `origin` with the race and class, and the class's gear and
/// abilities. Used by the harness's `start`, so a started game has what a new game has.
pub fn origin_world(
    rm: &Arc<ResMan>,
    names: &[(String, u16)],
    campaign: &Campaign,
    origin: &Origin,
    race: u32,
    class: u32,
) -> Result<(World, ObjectId)> {
    let mut world = World::new(Arc::clone(rm));
    world.set_resource_names(names);
    world.load_module(campaign)?;
    let hero = world.make_origin_hero(origin, race, class);
    // The creation's attribute pool is spent as the player of the class would (the chargen screens are not run).
    world.spend_starting_attributes(hero, class);
    world.spend_starting_talents(hero, class);
    Ok((world, hero))
}

/// What the screen's `Paperdoll.*` messages ask of the paperdoll: the camera preset, and the turn
/// (a drag sends the pointer's movement times -0.8, the buttons a step).
fn portrait_message(name: &str, args: &[String]) {
    let arg = |i: usize| {
        args.get(i)
            .and_then(|a| a.parse::<f32>().ok())
            .unwrap_or(0.0)
    };
    match name {
        "Paperdoll.SetCameraPreset" => portrait::set_camera_preset(arg(0) as u8),
        "Paperdoll.RotatePaperdollLeft" => portrait::rotate_paperdoll(-3.0),
        "Paperdoll.RotatePaperdollRight" => portrait::rotate_paperdoll(3.0),
        "Paperdoll.RotatePaperdollCamera" => portrait::rotate_paperdoll(arg(0)),
        _ => {}
    }
}

/// The campaigns' names for the `NewGame` screen: `GetMainModuleName(0)` and `(1)`. Set before the
/// screen opens, since it reads them while it starts.
pub fn set_campaign_names(screens: &mut GuiManager, names: &HashMap<usize, String>) {
    for (index, name) in names {
        screens.set_default(
            &format!("Client.MainModuleName.{index}"),
            HostValue::String(name.as_str().into()),
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn initial_paperdoll_has_preset_hair_before_a_race_or_class_is_chosen() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = dragonage::campaigns::Campaigns::discover(&dir);
        let campaign = campaigns.campaign(chargen::MODULE_ORIGINS).unwrap();
        let (rm, names) = campaigns.mount(&dir, campaign).unwrap();
        let mut creator = NewGame::new(Arc::new(rm), &names, chargen::MODULE_ORIGINS, campaign);
        for gender in [chargen::GENDER_MALE, chargen::GENDER_FEMALE] {
            creator.choices.gender = gender;
            let appearance = creator.hero(None).unwrap().appearance_data.unwrap();
            let hair = &appearance.head_parts[chargen::PART_HAIR];
            assert!(!hair.is_empty(), "no hair for gender {gender}");
            assert!(creator.rm.has(hair, filetype::from_extension("mmh").unwrap()));
        }
    }

    /// Pass 738: the stubble slider scales the face node's facial-hair weights, and the extra sliders name labels the
    /// movie's list has.
    #[test]
    fn the_stubble_slider_scales_the_facial_hair_weights() {
        let mut nodes = vec![MorphTarget {
            name: "FaceM1".into(),
            translation: [0.0; 3],
            declared_vertex_count: 0,
            vertices: Vec::new(),
            textures: Vec::new(),
            parameters: vec![(
                "g_vFacialHairWeights".into(),
                vec![[0.5, 0.0, 0.0, 0.25]; 2],
            )],
        }];
        scale_stubble(&mut nodes, 4);
        assert_eq!(nodes[0].parameters[0].1[1], [1.0, 0.0, 0.0, 0.5]);
        scale_stubble(&mut nodes, 0);
        assert_eq!(nodes[0].parameters[0].1[0], [0.0; 4]);
        nodes[0]
            .parameters
            .push(("mml_fAgeBlendWeight".into(), vec![[0.25; 4]]));
        scale_face_parameter(&mut nodes, "mml_fAgeBlendWeight", 4);
        assert_eq!(nodes[0].parameters[1].1[0], [0.5; 4]);
        for (label, _) in EXTRA_TARGETS {
            assert!(EXTRAS.iter().any(|e| e.1 == label), "{label}");
        }
        // Pass 746: the Jaw / Cheeks group's seven other sliders drive the jaw and cheek targets
        for (label, group) in EXTRA_TARGETS
            .iter()
            .filter(|e| e.0 >= 374739 && e.0 <= 374745)
        {
            assert!(matches!(*group, "JAW" | "CHK"), "{label}");
            assert!(EXTRAS.iter().any(|e| e.1 == *label && e.0 == 7), "{label}");
        }
    }

    use super::*;

    /// Pass 663: every shape slider names its own target group and a screen group the movie has, and the mouth, ear and
    /// neck groups the install's presets name are among them.
    #[test]
    fn the_shape_sliders_have_their_own_groups_and_screen_groups() {
        for (n, &(name, group, _)) in SHAPES.iter().enumerate() {
            assert!((group as usize) < GROUPS.len(), "{name}: group {group}");
            assert!(
                SHAPES.iter().skip(n + 1).all(|s| s.0 != name),
                "{name} twice"
            );
        }
        for wanted in ["MTH", "EAR", "NEC"] {
            assert!(SHAPES.iter().any(|s| s.0 == wanted), "{wanted}");
        }
        // The ear and neck sliders share the Neck / Ears group, which `GROUPS` greys out until a slider is in it
        assert_eq!(GROUPS[8].0, 374746);
        assert!(SHAPES.iter().filter(|s| s.1 == 8).count() == 2);
    }
}
