#[cfg(any(test, target_os = "android"))]
mod inbox;
#[cfg(not(target_os = "android"))]
pub(crate) mod offscreen;

mod reading;
use crate::data::{
    Action, Document, DocumentPart, Entry, ReadingPosition, ReadingPositionLookup, Store,
};
use std::{
    collections::HashMap,
    error::Error,
    path::{Path, PathBuf},
    sync::Arc,
};
use worldrunner::glam::{UVec2, Vec2};
use worldrunner::{
    scene::{
        camera::ViewConvention,
        gpu::{simulation::UiOverlay, CameraPose},
        plan::{RenderScene, SceneCamera, SceneGeometry, SceneParts, SceneResources},
        viewer::{
            ActivityReason, CapturePoolPolicy, FrameProfile, OrbitLimits, PresentMode,
            PresentationBudget, RetainedDriver, RetainedEvent, RetainedEventHost, RetainedHost,
            RetainedInput, RetainedTick, RetainedUpdate, ToneMap, ViewerOptions, ViewerStart,
            WindowMode, WindowSizeUnit,
        },
    },
    simulation::{
        ui::{
            contribution, Canvas, CanvasMode, CanvasRenderer, FontBook, FontId, HorizontalAlign,
            RectTransform, TextRun, UiAction, UiControl, UiError, UiExtraUv, UiGeometry, UiKey,
            UiLayout, UiLimits, UiRouter, UiSemantics, UiStyle, UiVertex, VerticalAlign,
        },
        ComponentDesc, ComponentHandle, ObjectDesc, ObjectHandle, ParentSpace, PointerButton,
        PointerEvent, World, WorldSettings,
    },
};

const WINDOW_SIZE: [u32; 2] = [1400, 900];
const BONE: [f32; 4] = [0.96, 0.94, 0.87, 1.0];
const MUTED: [f32; 4] = [0.70, 0.70, 0.68, 1.0];
const YELLOW: [f32; 4] = [0.97, 0.90, 0.20, 1.0];
const SURFACE: [f32; 4] = [0.12, 0.13, 0.14, 1.0];
const BUTTON_SURFACE: [f32; 4] = [0.18, 0.19, 0.20, 1.0];
const COMPACT_WIDTH: u32 = 800;
const UNSUPPORTED_IMPORTED_CONTENT: &str =
    "UNSUPPORTED IMPORTED CONTENT\nThis reader cannot display one or more glyphs.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Page {
    Deck,
    Library,
    History,
    Reader,
}

#[derive(Clone, Debug)]
enum Command {
    Navigate(Page),
    OpenCurrent,
    OpenMore,
    PreviousPage,
    NextPage,
    SkipCurrent,
    SaveCurrent,
    Undo,
    OpenEntry(String),
    ToggleSaved,
    ToggleRead,
    Back,
}

struct CollectionRow {
    object: ObjectHandle,
    text: ComponentHandle,
}

#[derive(Clone, Copy)]
struct WidgetPlacement {
    left: f32,
    right: f32,
    y: f32,
    height: f32,
}

impl WidgetPlacement {
    const fn new(left: f32, right: f32, y: f32, height: f32) -> Self {
        Self {
            left,
            right,
            y,
            height,
        }
    }
}

#[derive(Clone, Copy)]
struct TextStyle {
    font: FontId,
    size: f32,
    color: [f32; 4],
}

struct Reader {
    world: World,
    fonts: Arc<FontBook>,
    router: UiRouter,
    store: Store,
    sans_font: FontId,
    serif_font: FontId,
    page: Page,
    origin_page: Page,
    entry_id: Option<String>,
    show_more: bool,
    document: Option<Document>,
    reading_pages: Vec<reading::ReadingPage>,
    reading_page: usize,
    reading_position: Option<ReadingPosition>,
    reading_layout_key: Option<(u32, u32, u32)>,
    reading_unsupported: bool,
    size: [u32; 2],
    panel_rect: ComponentHandle,
    panel_renderer: ComponentHandle,
    deck_hit_area: Option<ObjectHandle>,
    layout_size: [u32; 2],
    last_pointer: Option<[f64; 2]>,
    pointer_start: Option<[f64; 2]>,
    published_size: Option<[u32; 2]>,
    cancelled_pointer: bool,
    commands: HashMap<ObjectHandle, Command>,
    button_objects: HashMap<&'static str, ObjectHandle>,
    labels: HashMap<&'static str, ComponentHandle>,
    label_cache: HashMap<&'static str, String>,
    widget_objects: HashMap<&'static str, ObjectHandle>,
    widget_placements: HashMap<&'static str, WidgetPlacement>,
    rows: Vec<CollectionRow>,
    groups: [ObjectHandle; 3],
    #[cfg(target_os = "android")]
    inbox: Option<inbox::InboxWorker>,
}

impl Reader {
    fn new(store: Store) -> Result<Self, Box<dyn Error>> {
        let mut world = World::new(WorldSettings::default())?;
        let mut font_book = FontBook::new(UiLimits::default())?;
        let sans = font_book
            .register(include_bytes!("../../assets/fonts/DMSans_400Regular.ttf").to_vec())?;
        let bold =
            font_book.register(include_bytes!("../../assets/fonts/DMSans_700Bold.ttf").to_vec())?;
        let serif = font_book
            .register(include_bytes!("../../assets/fonts/Lora_400Regular.ttf").to_vec())?;
        let fonts = Arc::new(font_book);
        let router = UiRouter::with_fonts(fonts.clone());
        let root = create_root(&mut world)?;
        let (_panel, panel_rect, panel_renderer) = create_panel(&mut world, root)?;
        let deck_group = create_group(&mut world, root)?;
        let collection_group = create_group(&mut world, root)?;
        let reader_group = create_group(&mut world, root)?;
        let groups = [deck_group, collection_group, reader_group];
        let mut reader = Self {
            world,
            fonts,
            router,
            store,
            sans_font: sans,
            serif_font: serif,
            page: Page::Deck,
            origin_page: Page::Deck,
            entry_id: None,
            show_more: false,
            document: None,
            reading_pages: Vec::new(),
            reading_page: 0,
            reading_position: None,
            reading_layout_key: None,
            reading_unsupported: false,
            size: WINDOW_SIZE,
            panel_rect,
            panel_renderer,
            deck_hit_area: None,
            layout_size: WINDOW_SIZE,
            last_pointer: None,
            pointer_start: None,
            published_size: None,
            cancelled_pointer: false,
            commands: HashMap::new(),
            button_objects: HashMap::new(),
            labels: HashMap::new(),
            label_cache: HashMap::new(),
            widget_objects: HashMap::new(),
            widget_placements: HashMap::new(),
            rows: Vec::new(),
            groups,
            #[cfg(target_os = "android")]
            inbox: None,
        };
        reader.build_rail(root, sans, bold)?;
        reader.build_deck(deck_group, sans, bold, serif)?;
        reader.build_collection(collection_group, sans, bold)?;
        reader.build_reader(reader_group, sans, bold, serif)?;
        reader
            .set_page(Page::Deck)
            .map_err(|error| error.to_string())?;
        reader.refresh()?;
        Ok(reader)
    }

    #[cfg(target_os = "android")]
    fn enable_inbox(
        &mut self,
        host: &mut RetainedHost,
        inbox_directory: PathBuf,
        database_path: PathBuf,
    ) -> Result<(), Box<dyn Error>> {
        let queue = host.work_queue(1, 1)?;
        let mut worker = inbox::InboxWorker::new(inbox_directory, database_path, queue);
        worker.start_cold_launch();
        self.inbox = Some(worker);
        Ok(())
    }

    #[cfg(target_os = "android")]
    fn handle_inbox_event(&mut self, event: &RetainedEvent) -> Result<(), String> {
        let mut refresh = false;
        if let Some(worker) = &mut self.inbox {
            match event {
                RetainedEvent::Input(RetainedInput::Focused(false)) => worker.backgrounded(),
                RetainedEvent::Input(RetainedInput::Focused(true)) => worker.foregrounded(),
                RetainedEvent::WorkReady => refresh = worker.work_ready(),
                _ => {}
            }
        }
        if refresh {
            self.refresh()?;
        }
        Ok(())
    }

    fn build_rail(
        &mut self,
        root: ObjectHandle,
        sans: FontId,
        bold: FontId,
    ) -> Result<(), Box<dyn Error>> {
        self.add_text(
            root,
            "SKULLFEED",
            "SKULLFEED",
            TextStyle {
                font: sans,
                size: 32.0,
                color: YELLOW,
            },
            WidgetPlacement::new(0.035, 0.22, 0.91, 42.0),
        )?;
        self.add_text(
            root,
            "TAGLINE",
            "DOOMSCROLL PRODUCTIVELY",
            TextStyle {
                font: bold,
                size: 13.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.035, 0.22, 0.86, 30.0),
        )?;
        self.add_button(
            root,
            "DECK",
            "[  DECK  ]",
            Command::Navigate(Page::Deck),
            sans,
            WidgetPlacement::new(0.035, 0.22, 0.75, 52.0),
        )?;
        self.add_button(
            root,
            "LIBRARY",
            "[ LIBRARY ]",
            Command::Navigate(Page::Library),
            sans,
            WidgetPlacement::new(0.035, 0.22, 0.68, 52.0),
        )?;
        self.add_button(
            root,
            "HISTORY",
            "[ HISTORY ]",
            Command::Navigate(Page::History),
            sans,
            WidgetPlacement::new(0.035, 0.22, 0.61, 52.0),
        )?;
        self.add_text(
            root,
            "EDITION",
            "EDITION 15  /  SIX IDEAS",
            TextStyle {
                font: sans,
                size: 13.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.035, 0.22, 0.47, 38.0),
        )?;
        self.add_text(
            root,
            "STATUS",
            "READY OFFLINE",
            TextStyle {
                font: sans,
                size: 13.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.035, 0.22, 0.23, 32.0),
        )?;
        self.add_button(
            root,
            "UNDO",
            "[ UNDO ]",
            Command::Undo,
            sans,
            WidgetPlacement::new(0.035, 0.22, 0.13, 52.0),
        )?;
        Ok(())
    }

    fn build_deck(
        &mut self,
        group: ObjectHandle,
        sans: FontId,
        bold: FontId,
        serif: FontId,
    ) -> Result<(), Box<dyn Error>> {
        self.deck_hit_area =
            Some(self.add_hit_area(group, 0.30, 0.95, 0.54, 500.0, Command::OpenCurrent)?);
        self.add_text(
            group,
            "DECK_EYEBROW",
            "YOUR NEXT IDEA",
            TextStyle {
                font: bold,
                size: 14.0,
                color: YELLOW,
            },
            WidgetPlacement::new(0.33, 0.93, 0.86, 32.0),
        )?;
        self.add_text(
            group,
            "DECK_TITLE",
            "",
            TextStyle {
                font: serif,
                size: 34.0,
                color: BONE,
            },
            WidgetPlacement::new(0.33, 0.93, 0.75, 78.0),
        )?;
        self.add_text(
            group,
            "DECK_SUMMARY",
            "",
            TextStyle {
                font: serif,
                size: 21.0,
                color: BONE,
            },
            WidgetPlacement::new(0.34, 0.92, 0.59, 150.0),
        )?;
        self.add_text(
            group,
            "DECK_MORE",
            "",
            TextStyle {
                font: sans,
                size: 16.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.34, 0.92, 0.39, 98.0),
        )?;
        self.add_button(
            group,
            "OPEN",
            "[ OPEN SUMMARY ]",
            Command::OpenCurrent,
            sans,
            WidgetPlacement::new(0.33, 0.51, 0.21, 58.0),
        )?;
        self.add_button(
            group,
            "SKIP",
            "[ SKIP  <- ]",
            Command::SkipCurrent,
            sans,
            WidgetPlacement::new(0.54, 0.71, 0.21, 58.0),
        )?;
        self.add_button(
            group,
            "SAVE",
            "[ SAVE  ^ ]",
            Command::SaveCurrent,
            sans,
            WidgetPlacement::new(0.74, 0.92, 0.21, 58.0),
        )?;
        self.add_button(
            group,
            "MORE",
            "[ MORE  -> ]",
            Command::OpenMore,
            sans,
            WidgetPlacement::new(0.33, 0.92, 0.13, 58.0),
        )?;
        Ok(())
    }

    fn build_collection(
        &mut self,
        group: ObjectHandle,
        sans: FontId,
        bold: FontId,
    ) -> Result<(), Box<dyn Error>> {
        self.add_text(
            group,
            "COLLECTION_TITLE",
            "LIBRARY",
            TextStyle {
                font: bold,
                size: 30.0,
                color: YELLOW,
            },
            WidgetPlacement::new(0.33, 0.93, 0.84, 58.0),
        )?;
        self.add_text(
            group,
            "COLLECTION_STATUS",
            "",
            TextStyle {
                font: sans,
                size: 15.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.33, 0.93, 0.76, 38.0),
        )?;
        for index in 0_u8..6 {
            let y = 0.67 - f32::from(index) * 0.085;
            let (object, text) = self.add_list_row(group, sans, 0.33, 0.93, y)?;
            self.rows.push(CollectionRow { object, text });
        }
        self.add_text(
            group,
            "COLLECTION_EMPTY",
            "",
            TextStyle {
                font: sans,
                size: 17.0,
                color: MUTED,
            },
            WidgetPlacement::new(0.34, 0.92, 0.51, 80.0),
        )?;
        Ok(())
    }

    fn build_reader(
        &mut self,
        group: ObjectHandle,
        sans: FontId,
        bold: FontId,
        serif: FontId,
    ) -> Result<(), Box<dyn Error>> {
        self.add_text(
            group,
            "READER_EYEBROW",
            "SUMMARY",
            TextStyle {
                font: bold,
                size: 14.0,
                color: YELLOW,
            },
            WidgetPlacement::new(0.33, 0.93, 0.87, 32.0),
        )?;
        self.add_text(
            group,
            "READER_TITLE",
            "",
            TextStyle {
                font: serif,
                size: 32.0,
                color: BONE,
            },
            WidgetPlacement::new(0.33, 0.93, 0.77, 72.0),
        )?;
        self.add_text(
            group,
            "READER_CONTENT",
            "",
            TextStyle {
                font: serif,
                size: 19.0,
                color: BONE,
            },
            WidgetPlacement::new(0.34, 0.92, 0.54, 280.0),
        )?;
        self.add_button(
            group,
            "READER_PREVIOUS",
            "[ PREVIOUS PAGE ]",
            Command::PreviousPage,
            sans,
            WidgetPlacement::new(0.33, 0.61, 0.30, 48.0),
        )?;
        self.add_button(
            group,
            "READER_NEXT",
            "[ NEXT PAGE ]",
            Command::NextPage,
            sans,
            WidgetPlacement::new(0.64, 0.92, 0.30, 48.0),
        )?;
        self.add_button(
            group,
            "READER_BACK",
            "[ BACK ]",
            Command::Back,
            sans,
            WidgetPlacement::new(0.33, 0.47, 0.17, 54.0),
        )?;
        self.add_button(
            group,
            "READER_MORE",
            "[ SHOW MORE ]",
            Command::OpenMore,
            sans,
            WidgetPlacement::new(0.49, 0.68, 0.17, 54.0),
        )?;
        self.add_button(
            group,
            "READER_SAVE",
            "[ SAVE ]",
            Command::ToggleSaved,
            sans,
            WidgetPlacement::new(0.70, 0.92, 0.17, 54.0),
        )?;
        self.add_button(
            group,
            "READER_READ",
            "[ MARK READ ]",
            Command::ToggleRead,
            sans,
            WidgetPlacement::new(0.33, 0.60, 0.10, 54.0),
        )?;
        Ok(())
    }

    fn add_text(
        &mut self,
        parent: ObjectHandle,
        key: &'static str,
        text: &str,
        style: TextStyle,
        placement: WidgetPlacement,
    ) -> Result<ObjectHandle, Box<dyn Error>> {
        let (object, handle) = add_text_widget(&mut self.world, parent, text, style, placement)?;
        self.router
            .semantics
            .insert(object, UiSemantics::label(text));
        self.labels.insert(key, handle);
        self.label_cache.insert(key, text.to_owned());
        self.widget_objects.insert(key, object);
        self.widget_placements.insert(key, placement);
        Ok(object)
    }

    fn add_button(
        &mut self,
        parent: ObjectHandle,
        key: &'static str,
        label: &str,
        command: Command,
        font: FontId,
        placement: WidgetPlacement,
    ) -> Result<ObjectHandle, Box<dyn Error>> {
        let object = add_button_widget(&mut self.world, parent, label, font, placement)?;
        self.router.controls.insert(object, UiControl::button());
        self.router
            .semantics
            .insert(object, UiSemantics::label(label));
        self.router.styles.insert(
            object,
            UiStyle {
                focused: YELLOW,
                selected: YELLOW,
                hovered: [0.86, 0.78, 0.24, 1.0],
                pressed: [1.0, 0.96, 0.58, 1.0],
                ..UiStyle::default()
            },
        );
        self.commands.insert(object, command);
        self.button_objects.insert(key, object);
        self.widget_objects.insert(key, object);
        self.widget_placements.insert(key, placement);
        let handle = text_handle(&self.world, object)?;
        self.labels.insert(key, handle);
        self.label_cache.insert(key, label.to_owned());
        Ok(object)
    }

    fn add_hit_area(
        &mut self,
        parent: ObjectHandle,
        left: f32,
        right: f32,
        y: f32,
        height: f32,
        command: Command,
    ) -> Result<ObjectHandle, Box<dyn Error>> {
        let object = create_rect(&mut self.world, parent, left, right, y, height)?;
        self.router.controls.insert(object, UiControl::button());
        self.router
            .semantics
            .insert(object, UiSemantics::label("Open the current card"));
        self.commands.insert(object, command);
        Ok(object)
    }

    fn add_list_row(
        &mut self,
        parent: ObjectHandle,
        font: FontId,
        left: f32,
        right: f32,
        y: f32,
    ) -> Result<(ObjectHandle, ComponentHandle), Box<dyn Error>> {
        let object = add_button_widget(
            &mut self.world,
            parent,
            "",
            font,
            WidgetPlacement::new(left, right, y, 58.0),
        )?;
        self.router.controls.insert(object, UiControl::button());
        self.router
            .semantics
            .insert(object, UiSemantics::label("Open edition entry"));
        self.router.styles.insert(
            object,
            UiStyle {
                focused: YELLOW,
                hovered: [0.86, 0.78, 0.24, 1.0],
                pressed: [1.0, 0.96, 0.58, 1.0],
                ..UiStyle::default()
            },
        );
        self.commands
            .insert(object, Command::OpenEntry(String::new()));
        let handle = text_handle(&self.world, object)?;
        Ok((object, handle))
    }

    fn set_page(&mut self, page: Page) -> Result<(), worldrunner::simulation::WorldError> {
        self.page = page;
        if page != Page::Reader {
            self.entry_id = None;
            self.show_more = false;
            self.document = None;
            self.reading_pages.clear();
            self.reading_page = 0;
            self.reading_position = None;
            self.reading_layout_key = None;
            self.reading_unsupported = false;
        }
        self.world.set_active(self.groups[0], page == Page::Deck)?;
        self.world.set_active(
            self.groups[1],
            matches!(page, Page::Library | Page::History),
        )?;
        self.world
            .set_active(self.groups[2], page == Page::Reader)?;
        Ok(())
    }

    fn layout(&self) -> Result<UiLayout, String> {
        self.world
            .ui_layout(UVec2::from(self.size), &self.router.layout)
            .map_err(|error| error.to_string())
    }

    fn apply_layout_mode(&mut self) -> Result<(), String> {
        if self.size.contains(&0) {
            return Ok(());
        }
        if self.size == self.layout_size {
            return Ok(());
        }
        self.published_size = None;
        let [width, height] = self.size;
        if width > height && (height < 740 || cfg!(target_os = "android")) {
            self.apply_landscape_layout()?;
        } else if width < COMPACT_WIDTH || width < height {
            self.apply_compact_layout()?;
        } else {
            self.restore_desktop_layout()?;
        }
        self.layout_size = self.size;
        Ok(())
    }

    fn apply_landscape_layout(&mut self) -> Result<(), String> {
        let viewport = UVec2::from(self.size).as_vec2();
        for key in ["TAGLINE", "STATUS", "EDITION"] {
            self.set_widget_active(key, false)?;
        }
        let placements = [
            ("SKULLFEED", 0.025, 0.23, 0.79, 0.10),
            ("DECK", 0.025, 0.22, 0.64, 0.105),
            ("LIBRARY", 0.025, 0.22, 0.51, 0.105),
            ("HISTORY", 0.025, 0.22, 0.38, 0.105),
            ("UNDO", 0.025, 0.22, 0.15, 0.105),
            ("DECK_EYEBROW", 0.26, 0.87, 0.82, 0.06),
            ("DECK_TITLE", 0.26, 0.87, 0.71, 0.15),
            ("DECK_SUMMARY", 0.26, 0.87, 0.51, 0.24),
            ("DECK_MORE", 0.26, 0.87, 0.29, 0.19),
            ("OPEN", 0.26, 0.445, 0.10, 0.12),
            ("SKIP", 0.455, 0.575, 0.10, 0.12),
            ("SAVE", 0.585, 0.715, 0.10, 0.12),
            ("MORE", 0.725, 0.87, 0.10, 0.12),
            ("READER_EYEBROW", 0.26, 0.87, 0.82, 0.06),
            ("READER_TITLE", 0.26, 0.87, 0.72, 0.13),
            ("READER_CONTENT", 0.26, 0.87, 0.47, 0.35),
            ("READER_PREVIOUS", 0.26, 0.56, 0.225, 0.09),
            ("READER_NEXT", 0.57, 0.87, 0.225, 0.09),
            ("READER_BACK", 0.26, 0.38, 0.10, 0.12),
            ("READER_MORE", 0.39, 0.52, 0.10, 0.12),
            ("READER_SAVE", 0.53, 0.66, 0.10, 0.12),
            ("READER_READ", 0.67, 0.87, 0.10, 0.12),
            ("COLLECTION_TITLE", 0.26, 0.87, 0.80, 0.10),
            ("COLLECTION_STATUS", 0.26, 0.87, 0.71, 0.065),
            ("COLLECTION_EMPTY", 0.26, 0.87, 0.45, 0.20),
        ];
        for (key, left, right, y, height) in placements {
            self.set_widget_placement(
                key,
                WidgetPlacement::new(left, right, y, viewport.y * height),
                true,
            )?;
        }
        let hit = self.deck_hit_area.ok_or("missing deck hit area")?;
        self.set_object_placement(
            hit,
            WidgetPlacement::new(0.26, 0.87, 0.52, viewport.y * 0.64),
        )?;
        let rows: Vec<_> = self.rows.iter().map(|row| row.object).collect();
        for (index, object) in (0_u16..).zip(rows) {
            let row = WidgetPlacement::new(
                0.26,
                0.87,
                0.61 - f32::from(index) * 0.10,
                viewport.y * 0.09,
            );
            self.set_object_placement(object, row)?;
            self.set_button_geometry(object, viewport.x * (row.right - row.left), row.height)?;
        }
        for (key, size) in [
            ("SKULLFEED", 28.0),
            ("DECK_TITLE", 26.0),
            ("DECK_SUMMARY", 19.0),
            ("DECK_MORE", 15.0),
            ("READER_TITLE", 24.0),
            ("READER_CONTENT", 17.0),
        ] {
            self.set_text_font_size(key, size * (viewport.x / 960.0).clamp(0.72, 1.4))?;
        }
        self.set_panel_layout(true)
    }

    fn apply_compact_layout(&mut self) -> Result<(), String> {
        for key in ["TAGLINE", "EDITION", "STATUS"] {
            self.set_widget_active(key, false)?;
        }

        let placements = [
            ("SKULLFEED", WidgetPlacement::new(0.04, 0.96, 0.96, 38.0)),
            ("DECK", WidgetPlacement::new(0.04, 0.25, 0.90, 42.0)),
            ("LIBRARY", WidgetPlacement::new(0.27, 0.48, 0.90, 42.0)),
            ("HISTORY", WidgetPlacement::new(0.50, 0.71, 0.90, 42.0)),
            ("UNDO", WidgetPlacement::new(0.73, 0.96, 0.90, 42.0)),
            ("DECK_EYEBROW", WidgetPlacement::new(0.05, 0.95, 0.84, 30.0)),
            ("DECK_TITLE", WidgetPlacement::new(0.05, 0.95, 0.75, 96.0)),
            (
                "DECK_SUMMARY",
                WidgetPlacement::new(0.06, 0.94, 0.59, 200.0),
            ),
            ("DECK_MORE", WidgetPlacement::new(0.06, 0.94, 0.42, 120.0)),
            ("OPEN", WidgetPlacement::new(0.05, 0.95, 0.30, 46.0)),
            ("SKIP", WidgetPlacement::new(0.05, 0.95, 0.235, 46.0)),
            ("SAVE", WidgetPlacement::new(0.05, 0.95, 0.17, 46.0)),
            ("MORE", WidgetPlacement::new(0.05, 0.95, 0.105, 46.0)),
            (
                "COLLECTION_TITLE",
                WidgetPlacement::new(0.05, 0.95, 0.82, 54.0),
            ),
            (
                "COLLECTION_STATUS",
                WidgetPlacement::new(0.05, 0.95, 0.76, 34.0),
            ),
            (
                "COLLECTION_EMPTY",
                WidgetPlacement::new(0.06, 0.94, 0.49, 90.0),
            ),
            (
                "READER_EYEBROW",
                WidgetPlacement::new(0.05, 0.95, 0.85, 30.0),
            ),
            ("READER_TITLE", WidgetPlacement::new(0.05, 0.95, 0.76, 82.0)),
            (
                "READER_CONTENT",
                WidgetPlacement::new(0.06, 0.94, 0.55, 250.0),
            ),
            (
                "READER_PREVIOUS",
                WidgetPlacement::new(0.05, 0.49, 0.35, 44.0),
            ),
            ("READER_NEXT", WidgetPlacement::new(0.51, 0.95, 0.35, 44.0)),
            ("READER_BACK", WidgetPlacement::new(0.05, 0.95, 0.27, 44.0)),
            ("READER_MORE", WidgetPlacement::new(0.05, 0.95, 0.205, 44.0)),
            ("READER_SAVE", WidgetPlacement::new(0.05, 0.95, 0.14, 44.0)),
            ("READER_READ", WidgetPlacement::new(0.05, 0.95, 0.075, 44.0)),
        ];
        let height = UVec2::from(self.size).as_vec2().y;
        for (key, mut placement) in placements {
            // Leave space for Android system bars on edge-to-edge surfaces.
            placement.y = 0.092 + placement.y * 0.846;
            placement.height *= (height / 960.0).min(1.0);
            self.set_widget_placement(key, placement, true)?;
        }

        let hit_area = self
            .deck_hit_area
            .ok_or_else(|| "deck hit area is missing".to_owned())?;
        self.set_object_placement(
            hit_area,
            WidgetPlacement::new(0.04, 0.96, 0.59, height * 0.41),
        )?;
        let row_objects: Vec<_> = self.rows.iter().map(|row| row.object).collect();
        for (index, object) in (0_u16..).zip(row_objects) {
            let placement = WidgetPlacement::new(0.05, 0.95, 0.66 - f32::from(index) * 0.095, 54.0);
            self.set_object_placement(object, placement)?;
            let width = UVec2::from(self.size).as_vec2().x * (placement.right - placement.left);
            self.set_button_geometry(object, width, placement.height)?;
        }
        self.set_text_font_size("SKULLFEED", 28.0)?;
        for (key, size) in [
            ("DECK_TITLE", 28.0),
            ("DECK_SUMMARY", 19.0),
            ("DECK_MORE", 15.0),
            ("COLLECTION_TITLE", 26.0),
            ("COLLECTION_STATUS", 13.0),
            ("COLLECTION_EMPTY", 16.0),
            ("READER_TITLE", 28.0),
            ("READER_CONTENT", 17.0),
        ] {
            self.set_text_font_size(key, size)?;
        }
        self.set_panel_layout(true)
    }

    fn restore_desktop_layout(&mut self) -> Result<(), String> {
        for key in ["TAGLINE", "EDITION", "STATUS"] {
            self.set_widget_active(key, true)?;
        }
        let placements: Vec<_> = self
            .widget_placements
            .iter()
            .map(|(key, placement)| (*key, *placement))
            .collect();
        for (key, placement) in placements {
            self.set_widget_placement(key, placement, false)?;
        }
        let hit_area = self
            .deck_hit_area
            .ok_or_else(|| "deck hit area is missing".to_owned())?;
        self.set_object_placement(hit_area, WidgetPlacement::new(0.30, 0.95, 0.54, 500.0))?;
        let row_objects: Vec<_> = self.rows.iter().map(|row| row.object).collect();
        for (index, object) in (0_u16..).zip(row_objects) {
            let placement = WidgetPlacement::new(0.33, 0.93, 0.67 - f32::from(index) * 0.085, 58.0);
            self.set_object_placement(object, placement)?;
            self.set_button_geometry(object, 220.0, placement.height)?;
        }
        for (key, size) in [
            ("SKULLFEED", 32.0),
            ("DECK_TITLE", 34.0),
            ("DECK_SUMMARY", 21.0),
            ("DECK_MORE", 16.0),
            ("COLLECTION_TITLE", 30.0),
            ("COLLECTION_STATUS", 15.0),
            ("COLLECTION_EMPTY", 17.0),
            ("READER_TITLE", 32.0),
            ("READER_CONTENT", 19.0),
        ] {
            self.set_text_font_size(key, size)?;
        }
        self.set_panel_layout(false)
    }

    fn set_widget_active(&mut self, key: &'static str, active: bool) -> Result<(), String> {
        let object = self
            .widget_objects
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing widget {key}"))?;
        self.world
            .set_active(object, active)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn set_widget_placement(
        &mut self,
        key: &'static str,
        placement: WidgetPlacement,
        compact: bool,
    ) -> Result<(), String> {
        let object = self
            .widget_objects
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing widget {key}"))?;
        self.set_object_placement(object, placement)?;
        if self.button_objects.contains_key(key) {
            let width = if compact {
                UVec2::from(self.size).as_vec2().x * (placement.right - placement.left)
            } else {
                220.0
            };
            self.set_button_geometry(object, width, placement.height)?;
        }
        Ok(())
    }

    fn set_object_placement(
        &mut self,
        object: ObjectHandle,
        placement: WidgetPlacement,
    ) -> Result<(), String> {
        let handle = self
            .world
            .published_components()
            .find(|component| {
                component.object == object
                    && matches!(component.desc, ComponentDesc::RectTransform(_))
            })
            .map(|component| component.handle)
            .ok_or_else(|| "widget lost its rectangle transform".to_owned())?;
        let component = self
            .world
            .component(handle)
            .map_err(|error| error.to_string())?;
        let ComponentDesc::RectTransform(mut rect) = component.desc.clone() else {
            return Err("widget rectangle transform changed type".into());
        };
        rect.anchor_min = Vec2::new(placement.left, placement.y);
        rect.anchor_max = Vec2::new(placement.right, placement.y);
        rect.size_delta = Vec2::new(0.0, placement.height);
        rect.anchored_position = Vec2::ZERO;
        self.world
            .set_component(handle, ComponentDesc::RectTransform(rect))
            .map_err(|error| error.to_string())
    }

    fn set_button_geometry(
        &mut self,
        object: ObjectHandle,
        width: f32,
        height: f32,
    ) -> Result<(), String> {
        let (handle, mut renderer) = self
            .world
            .published_components()
            .find_map(|component| match &component.desc {
                ComponentDesc::CanvasRenderer(renderer) if component.object == object => {
                    Some((component.handle, renderer.clone()))
                }
                _ => None,
            })
            .ok_or_else(|| "button lost its background renderer".to_owned())?;
        let geometry = panel_geometry(Vec2::new(width, height), BUTTON_SURFACE)
            .map_err(|error| error.to_string())?;
        renderer.geometry = Some(Arc::new(geometry));
        self.world
            .set_component(handle, ComponentDesc::CanvasRenderer(renderer))
            .map_err(|error| error.to_string())
    }

    fn set_text_font_size(&mut self, key: &'static str, size: f32) -> Result<(), String> {
        let handle = self
            .labels
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing text widget {key}"))?;
        let component = self
            .world
            .component(handle)
            .map_err(|error| error.to_string())?;
        let ComponentDesc::Text(mut run) = component.desc.clone() else {
            return Err("reader label lost its text component".into());
        };
        if (run.font_size - size).abs() < f32::EPSILON {
            return Ok(());
        }
        run.font_size = size;
        self.world
            .set_component(handle, ComponentDesc::Text(run))
            .map_err(|error| error.to_string())
    }

    fn set_panel_layout(&mut self, compact: bool) -> Result<(), String> {
        let rect = if compact {
            RectTransform {
                anchor_min: Vec2::new(0.025, 0.025),
                anchor_max: Vec2::new(0.975, 0.875),
                pivot: Vec2::splat(0.5),
                size_delta: Vec2::ZERO,
                anchored_position: Vec2::ZERO,
            }
        } else {
            RectTransform {
                anchor_min: Vec2::new(0.63, 0.52),
                anchor_max: Vec2::new(0.63, 0.52),
                pivot: Vec2::splat(0.5),
                size_delta: Vec2::new(870.0, 690.0),
                anchored_position: Vec2::ZERO,
            }
        };
        self.world
            .set_component(self.panel_rect, ComponentDesc::RectTransform(rect))
            .map_err(|error| error.to_string())?;
        let size = if compact {
            Vec2::new(
                UVec2::from(self.size).as_vec2().x * 0.95,
                UVec2::from(self.size).as_vec2().y * 0.85,
            )
        } else {
            Vec2::new(870.0, 690.0)
        };
        let geometry = panel_geometry(size, SURFACE).map_err(|error| error.to_string())?;
        let component = self
            .world
            .component(self.panel_renderer)
            .map_err(|error| error.to_string())?;
        let ComponentDesc::CanvasRenderer(mut renderer) = component.desc.clone() else {
            return Err("reader panel lost its background renderer".into());
        };
        renderer.geometry = Some(Arc::new(geometry));
        self.world
            .set_component(self.panel_renderer, ComponentDesc::CanvasRenderer(renderer))
            .map_err(|error| error.to_string())
    }

    fn refresh(&mut self) -> Result<(), String> {
        self.published_size = None;
        let entries = self.store.entries().map_err(|error| error.to_string())?;
        self.refresh_deck(&entries)?;
        self.refresh_reader(&entries)?;
        self.refresh_collection(&entries)
    }

    fn refresh_deck(&mut self, entries: &[Entry]) -> Result<(), String> {
        if let Some(entry) = entries.iter().find(|entry| entry.queued) {
            let position = entries
                .iter()
                .position(|item| item.id == entry.id)
                .unwrap_or(0)
                + 1;
            let queued = entries.iter().filter(|item| item.queued).count();
            self.set_label(
                "DECK_EYEBROW",
                &format!("CARD {position} OF {}  /  {queued} IN DECK", entries.len()),
            )?;
            let title = display_imported_text(&self.fonts, self.serif_font, &entry.title)?;
            self.set_label("DECK_TITLE", &title)?;
            let summary = display_imported_text(&self.fonts, self.serif_font, &entry.summary)?;
            self.set_label("DECK_SUMMARY", &summary)?;
            let heading =
                reading::plain_heading(entry.more.lines().next().unwrap_or("A deeper section"));
            let heading = display_imported_text(&self.fonts, self.sans_font, heading)?;
            if heading == UNSUPPORTED_IMPORTED_CONTENT {
                self.set_label("DECK_MORE", &heading)?;
            } else {
                self.set_label(
                    "DECK_MORE",
                    &format!("MORE: {heading}\n\nSwipe right for the worked example and full explanation."),
                )?;
            }
        } else {
            self.set_label("DECK_EYEBROW", "EDITION COMPLETE")?;
            self.set_label("DECK_TITLE", "Your deck is clear")?;
            self.set_label(
                "DECK_SUMMARY",
                "Explore your saved ideas in Library, or revisit a decision in History.",
            )?;
            self.set_label("DECK_MORE", "Saved ideas remain available offline.")?;
        }
        Ok(())
    }

    fn refresh_reader(&mut self, entries: &[Entry]) -> Result<(), String> {
        let reader_entry = self
            .entry_id
            .as_ref()
            .and_then(|id| entries.iter().find(|entry| &entry.id == id))
            .cloned();
        if let Some(entry) = reader_entry {
            let title = display_imported_text(&self.fonts, self.serif_font, &entry.title)?;
            self.set_label("READER_TITLE", &title)?;
            self.set_label(
                "READER_EYEBROW",
                if self.show_more {
                    "MORE  /  DEEPER SECTION"
                } else {
                    "SUMMARY  /  READER"
                },
            )?;
            let content = self.reader_page_content(&entry)?;
            self.set_label("READER_CONTENT", &content)?;
            self.set_button_label(
                "READER_SAVE",
                if entry.saved {
                    "[ UNSAVE ]"
                } else {
                    "[ SAVE ]"
                },
            )?;
            self.set_button_label(
                "READER_READ",
                if entry.read {
                    "[ MARK UNREAD ]"
                } else {
                    "[ MARK READ ]"
                },
            )?;
            self.commands
                .insert(self.button_object("READER_SAVE")?, Command::ToggleSaved);
            self.commands
                .insert(self.button_object("READER_READ")?, Command::ToggleRead);
        } else {
            self.set_label("READER_TITLE", "Choose an idea to read")?;
            self.set_label(
                "READER_CONTENT",
                "Open a card from Deck, Library or History.",
            )?;
            self.set_widget_active("READER_PREVIOUS", false)?;
            self.set_widget_active("READER_NEXT", false)?;
        }
        Ok(())
    }

    fn reader_page_content(&mut self, entry: &Entry) -> Result<String, String> {
        let document = self
            .document
            .as_ref()
            .ok_or_else(|| "reader document is missing".to_owned())?;
        let part = if self.show_more {
            DocumentPart::More
        } else {
            DocumentPart::Summary
        };
        let content_object = self
            .widget_objects
            .get("READER_CONTENT")
            .copied()
            .ok_or_else(|| "reader content widget is missing".to_owned())?;
        let rect = self
            .layout()?
            .rect(content_object)
            .ok_or_else(|| "reader content has no resolved rectangle".to_owned())?
            .size;
        let handle = self.labels["READER_CONTENT"];
        let component = self
            .world
            .component(handle)
            .map_err(|error| error.to_string())?;
        let ComponentDesc::Text(run) = &component.desc else {
            return Err("reader content lost its text component".into());
        };
        let layout_key = (rect.x.to_bits(), rect.y.to_bits(), run.font_size.to_bits());
        let rebuild = self.reading_layout_key != Some(layout_key)
            || (self.reading_pages.is_empty() && !self.reading_unsupported);
        if rebuild {
            let source = match part {
                DocumentPart::Summary => &entry.summary,
                DocumentPart::More => &entry.more,
            };
            let rendered = reading::plain_markdown_headings(source);
            let rendered = display_imported_text(&self.fonts, self.serif_font, &rendered)?;
            if rendered == UNSUPPORTED_IMPORTED_CONTENT {
                self.reading_pages.clear();
                self.reading_layout_key = Some(layout_key);
                self.reading_unsupported = true;
                self.set_widget_active("READER_PREVIOUS", false)?;
                self.set_widget_active("READER_NEXT", false)?;
                return Ok(rendered);
            }

            self.reading_pages = reading::pages_for(
                document,
                part,
                &self.fonts,
                self.serif_font,
                run.font_size,
                rect,
            )?;
            self.reading_layout_key = Some(layout_key);
            self.reading_unsupported = false;
            let restored_page = self
                .reading_position
                .as_ref()
                .and_then(|position| reading::mapped_location(document, position).ok())
                .and_then(|(saved_part, offset)| {
                    reading::page_for_location(&self.reading_pages, saved_part, offset)
                });
            self.reading_page = restored_page.unwrap_or(0);
            self.reading_position =
                reading::position_for_page(&self.reading_pages, self.reading_page).cloned();
        }
        if self.reading_unsupported {
            self.set_widget_active("READER_PREVIOUS", false)?;
            self.set_widget_active("READER_NEXT", false)?;
            return Ok(UNSUPPORTED_IMPORTED_CONTENT.to_owned());
        }

        let page_count = self.reading_pages.len();
        let page_index = self.reading_page.min(page_count.saturating_sub(1));
        self.reading_page = page_index;
        let visible = page_count > 1;
        self.set_widget_active("READER_PREVIOUS", visible)?;
        self.set_widget_active("READER_NEXT", visible)?;
        let previous = self.button_object("READER_PREVIOUS")?;
        let next = self.button_object("READER_NEXT")?;
        self.router.semantics.insert(
            previous,
            UiSemantics::label(format!(
                "Previous page, page {} of {page_count}",
                page_index + 1
            )),
        );
        self.router.semantics.insert(
            next,
            UiSemantics::label(format!(
                "Next page, page {} of {page_count}",
                page_index + 1
            )),
        );
        Ok(self
            .reading_pages
            .get(page_index)
            .map_or_else(String::new, |page| page.content.clone()))
    }

    fn refresh_collection(&mut self, entries: &[Entry]) -> Result<(), String> {
        let collection: Vec<_> = match self.page {
            Page::Library => entries.iter().filter(|entry| entry.saved).collect(),
            Page::History => entries.iter().filter(|entry| !entry.queued).collect(),
            _ => Vec::new(),
        };
        self.set_label(
            "COLLECTION_TITLE",
            if self.page == Page::Library {
                "LIBRARY"
            } else {
                "HISTORY"
            },
        )?;
        self.set_label(
            "COLLECTION_STATUS",
            &format!("{} IDEAS  /  SELECT ONE TO OPEN", collection.len()),
        )?;
        self.set_label(
            "COLLECTION_EMPTY",
            if collection.is_empty() {
                if self.page == Page::Library {
                    "No saved ideas yet. Save a card from Deck."
                } else {
                    "No history yet. Your first decision will appear here."
                }
            } else {
                ""
            },
        )?;
        for index in 0..self.rows.len() {
            let (object, text) = (self.rows[index].object, self.rows[index].text);
            if let Some(entry) = collection.get(index) {
                self.world
                    .set_active(object, true)
                    .map_err(|error| error.to_string())?;
                let title = display_imported_text(&self.fonts, self.sans_font, &entry.title)?;
                let state = format!(
                    "{}{}{}",
                    if entry.saved { "  | SAVED" } else { "" },
                    if entry.read { "  | READ" } else { "" },
                    if entry.queued { "  | QUEUED" } else { "" }
                );
                self.set_dynamic_text(text, &format!("{title}{state}"))?;
                self.commands
                    .insert(object, Command::OpenEntry(entry.id.clone()));
            } else {
                self.world
                    .set_active(object, false)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    fn set_label(&mut self, key: &'static str, value: &str) -> Result<(), String> {
        let Some(handle) = self.labels.get(key).copied() else {
            return Ok(());
        };
        if self
            .label_cache
            .get(key)
            .is_some_and(|cached| cached == value)
        {
            return Ok(());
        }
        self.set_dynamic_text(handle, value)?;
        self.label_cache.insert(key, value.to_owned());
        Ok(())
    }

    fn set_dynamic_text(&mut self, handle: ComponentHandle, value: &str) -> Result<(), String> {
        let component = self
            .world
            .component(handle)
            .map_err(|error| error.to_string())?;
        let ComponentDesc::Text(mut run) = component.desc.clone() else {
            return Err("reader label lost its text component".into());
        };
        if run.text == value {
            return Ok(());
        }
        let object = component.object;
        value.clone_into(&mut run.text);
        self.world
            .set_component(handle, ComponentDesc::Text(run))
            .map_err(|error| error.to_string())?;
        self.router
            .semantics
            .insert(object, UiSemantics::label(value));
        Ok(())
    }

    fn set_button_label(&mut self, key: &'static str, label: &str) -> Result<(), String> {
        let handle = self
            .labels
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing button {key}"))?;
        self.set_dynamic_text(handle, label)
    }

    fn button_object(&self, key: &'static str) -> Result<ObjectHandle, String> {
        self.button_objects
            .get(key)
            .copied()
            .ok_or_else(|| format!("missing button object for {key}"))
    }

    fn open_more(&mut self) -> Result<(), String> {
        let id = if let Some(id) = &self.entry_id {
            Some(id.clone())
        } else {
            self.store
                .entries()
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|entry| entry.queued)
                .map(|entry| entry.id)
        };
        if let Some(id) = id {
            if self.page == Page::Reader {
                self.persist_current_position()?;
            }
            self.store
                .apply(&id, Action::More)
                .map_err(|error| error.to_string())?;
            let origin = if self.page == Page::Reader {
                self.origin_page
            } else {
                Page::Deck
            };
            self.open_entry(id, origin, true)?;
        }
        Ok(())
    }

    fn open_entry(&mut self, id: String, origin: Page, more: bool) -> Result<(), String> {
        if self.page == Page::Reader {
            self.persist_current_position()?;
        }
        let entry = self
            .store
            .entries()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| format!("entry disappeared: {id}"))?;
        self.store
            .apply(&id, Action::Open)
            .map_err(|error| error.to_string())?;
        let revision = self
            .store
            .events()
            .map_err(|error| error.to_string())?
            .into_iter()
            .rev()
            .find(|event| event.entry_id == id)
            .map(|event| event.revision)
            .ok_or_else(|| format!("entry {id} has no revision event"))?;
        let document = Document::parse(
            id.clone(),
            revision,
            entry.summary.clone(),
            entry.more.clone(),
        );
        let stored_position = self
            .store
            .reading_position(&id, revision)
            .map_err(|error| error.to_string())?
            .map(|lookup| match lookup {
                ReadingPositionLookup::Current(position)
                | ReadingPositionLookup::RevisionChanged {
                    stored: position, ..
                } => position,
            });
        let restore_location = stored_position
            .as_ref()
            .and_then(|position| reading::mapped_location(&document, position).ok());
        let restore_location = if more
            && !restore_location
                .as_ref()
                .is_some_and(|(part, _)| *part == DocumentPart::More)
        {
            None
        } else {
            restore_location
        };
        let show_more = restore_location
            .as_ref()
            .map_or(more, |(part, _)| *part == DocumentPart::More);

        self.origin_page = origin;
        self.entry_id = Some(id);
        self.show_more = show_more;
        self.document = Some(document);
        self.reading_pages.clear();
        self.reading_page = 0;
        self.reading_position = if restore_location.is_some() {
            stored_position
        } else {
            None
        };
        self.reading_layout_key = None;
        self.reading_unsupported = false;
        self.set_page(Page::Reader)
            .map_err(|error| error.to_string())?;
        self.refresh()?;
        self.persist_current_position()
    }

    fn persist_current_position(&mut self) -> Result<(), String> {
        if let Some(position) = &self.reading_position {
            self.store
                .save_reading_position(position)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn navigate_reader_page(&mut self, next: bool) -> Result<(), String> {
        let page_count = self.reading_pages.len();
        if page_count < 2 {
            return Ok(());
        }
        let page = if next {
            self.reading_page.saturating_add(1).min(page_count - 1)
        } else {
            self.reading_page.saturating_sub(1)
        };
        if page != self.reading_page {
            self.reading_page = page;
            self.reading_position = reading::position_for_page(&self.reading_pages, page).cloned();
            self.persist_current_position()?;
        }
        Ok(())
    }

    fn execute(
        &mut self,
        command: Command,
        host: &mut RetainedEventHost<'_>,
    ) -> Result<(), String> {
        match command {
            Command::Navigate(page) => {
                if self.page == Page::Reader && page != Page::Reader {
                    self.persist_current_position()?;
                }
                self.set_page(page).map_err(|error| error.to_string())?;
            }
            Command::OpenCurrent => {
                if let Some(entry) = self
                    .store
                    .entries()
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .find(|entry| entry.queued)
                {
                    self.open_entry(entry.id, Page::Deck, false)?;
                }
            }
            Command::OpenMore => self.open_more()?,
            Command::PreviousPage => self.navigate_reader_page(false)?,
            Command::NextPage => self.navigate_reader_page(true)?,
            Command::SkipCurrent => self.apply_current(Action::Skip)?,
            Command::SaveCurrent => self.apply_current(Action::Save)?,
            Command::Undo => {
                if self.page == Page::Reader {
                    self.persist_current_position()?;
                }
                match self.store.undo() {
                    Ok(()) => self
                        .set_page(Page::Deck)
                        .map_err(|error| error.to_string())?,
                    Err(crate::data::StoreError::NothingToUndo) => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            Command::OpenEntry(id) if !id.is_empty() => {
                let origin = self.page;
                self.open_entry(id, origin, false)?;
            }
            Command::OpenEntry(_) => {}
            Command::ToggleSaved => {
                if let Some(entry) = self.reader_entry()? {
                    let action = if entry.saved {
                        Action::Unsave
                    } else {
                        Action::Save
                    };
                    self.store
                        .apply(&entry.id, action)
                        .map_err(|error| error.to_string())?;
                }
            }
            Command::ToggleRead => {
                if let Some(entry) = self.reader_entry()? {
                    let action = if entry.read {
                        Action::Unread
                    } else {
                        Action::Read
                    };
                    self.store
                        .apply(&entry.id, action)
                        .map_err(|error| error.to_string())?;
                }
            }
            Command::Back => {
                self.persist_current_position()?;
                self.set_page(self.origin_page)
                    .map_err(|error| error.to_string())?;
            }
        }
        self.refresh()?;
        let _ = host;
        Ok(())
    }

    fn apply_current(&mut self, action: Action) -> Result<(), String> {
        if let Some(entry) = self
            .store
            .entries()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|entry| entry.queued)
        {
            self.store
                .apply(&entry.id, action)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn reader_entry(&mut self) -> Result<Option<Entry>, String> {
        let Some(id) = self.entry_id.as_ref() else {
            return Ok(None);
        };
        Ok(self
            .store
            .entries()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|entry| &entry.id == id))
    }

    fn handle_response(
        &mut self,
        response: Vec<UiAction>,
        host: &mut RetainedEventHost<'_>,
    ) -> Result<(), String> {
        for action in response {
            if let UiAction::Activated { object } = action {
                if let Some(command) = self.commands.get(&object).cloned() {
                    self.execute(command, host)?;
                }
            }
        }
        Ok(())
    }

    fn handle_key(
        &mut self,
        key: &str,
        pressed: bool,
        repeat: bool,
        host: &mut RetainedEventHost<'_>,
    ) -> Result<(), String> {
        if !pressed || repeat {
            return Ok(());
        }
        let shortcut = match (self.page, key) {
            (_, "u") => Some(Command::Undo),
            (_, "l") => Some(Command::Navigate(Page::Library)),
            (_, "h") => Some(Command::Navigate(Page::History)),
            (Page::Reader, "s") => Some(Command::ToggleSaved),
            (Page::Reader, "r") => Some(Command::ToggleRead),
            _ => None,
        };
        if let Some(command) = shortcut {
            return self.execute(command, host);
        }
        if self.page == Page::Reader {
            match key {
                "pagedown" => return self.execute(Command::NextPage, host),
                "pageup" => return self.execute(Command::PreviousPage, host),
                _ => {}
            }
        }
        if key == "escape" {
            if self.page == Page::Reader {
                self.persist_current_position()?;
                self.set_page(self.origin_page)
                    .map_err(|error| error.to_string())?;
                self.refresh()?;
            } else if self.page != Page::Deck {
                self.set_page(Page::Deck)
                    .map_err(|error| error.to_string())?;
                self.refresh()?;
            } else {
                host.request_exit();
            }
            return Ok(());
        }
        if self.page == Page::Deck {
            let command = match key {
                "arrowleft" => Some(Command::SkipCurrent),
                "arrowup" => Some(Command::SaveCurrent),
                "arrowright" => Some(Command::OpenMore),
                _ => None,
            };
            if let Some(command) = command {
                self.execute(command, host)?;
                return Ok(());
            }
        }
        let layout = self.layout()?;
        let Some(key) = ui_key(key) else {
            return Ok(());
        };
        let response = self
            .router
            .key(&self.world, &layout, key, pressed, repeat)
            .map_err(|error| error.to_string())?;
        let before = self.page;
        self.handle_response(response.actions, host)?;
        if key == UiKey::Enter && before == self.page && self.page == Page::Deck {
            self.execute(Command::OpenCurrent, host)?;
        }
        Ok(())
    }

    fn handle_pointer(
        &mut self,
        event: PointerEvent,
        host: &mut RetainedEventHost<'_>,
    ) -> Result<(), String> {
        match event {
            PointerEvent::Moved(position) => {
                self.last_pointer = Some(position);
                if self.page == Page::Deck && !self.cancelled_pointer {
                    if let Some(start) = self.pointer_start {
                        if swipe_threshold_crossed(start, position) {
                            self.cancelled_pointer = true;
                            let layout = self.layout()?;
                            let response = self
                                .router
                                .pointer(&self.world, &layout, PointerEvent::Cancel)
                                .map_err(|error| error.to_string())?;
                            self.handle_response(response.actions, host)?;
                            return Ok(());
                        }
                    }
                }
                if !self.cancelled_pointer {
                    self.route_pointer(event, host)?;
                }
            }
            PointerEvent::Button { button, pressed } => {
                if button == PointerButton::Left && pressed {
                    self.pointer_start = if self.page == Page::Deck {
                        self.last_pointer
                    } else {
                        None
                    };
                    if self.cancelled_pointer {
                        // Focus loss cancels router capture, including the position used for hit testing.
                        if let Some(position) = self.last_pointer {
                            self.route_pointer(PointerEvent::Moved(position), host)?;
                        }
                    }
                    self.cancelled_pointer = false;
                    self.route_pointer(event, host)?;
                } else if button == PointerButton::Left && !pressed {
                    let start = self.pointer_start.take();
                    let end = self.last_pointer;
                    if let (Some(start), Some(end)) = (start, end) {
                        if let Some(command) = swipe_command(start, end) {
                            let layout = self.layout()?;
                            let response = self
                                .router
                                .pointer(&self.world, &layout, PointerEvent::Cancel)
                                .map_err(|error| error.to_string())?;
                            self.handle_response(response.actions, host)?;
                            self.execute(command, host)?;
                        } else if !self.cancelled_pointer {
                            self.route_pointer(event, host)?;
                        }
                    } else if !self.cancelled_pointer {
                        self.route_pointer(event, host)?;
                    }
                    self.cancelled_pointer = false;
                } else if !self.cancelled_pointer {
                    self.route_pointer(event, host)?;
                }
            }
            PointerEvent::Cancel => {
                self.pointer_start = None;
                self.cancelled_pointer = true;
                self.route_pointer(event, host)?;
            }
            PointerEvent::Wheel(_) => self.route_pointer(event, host)?,
        }
        Ok(())
    }

    fn route_pointer(
        &mut self,
        event: PointerEvent,
        host: &mut RetainedEventHost<'_>,
    ) -> Result<(), String> {
        let layout = self.layout()?;
        let response = self
            .router
            .pointer(&self.world, &layout, event)
            .map_err(|error| error.to_string())?;
        self.handle_response(response.actions, host)
    }

    fn publish(&mut self, host: &mut RetainedHost) -> Result<(), String> {
        let host_size = host.size();
        if self.size != host_size {
            self.size = host_size;
            self.published_size = None;
            if !self.size.contains(&0) {
                self.apply_layout_mode()?;
                self.refresh()?;
            }
        }
        if self.size.contains(&0) {
            return Ok(());
        }
        self.apply_layout_mode()?;
        if self.published_size == Some(self.size) {
            return Ok(());
        }
        let layout = self.layout()?;
        host.set_accessibility(
            self.router
                .semantic_update(&self.world, &layout)
                .map_err(|error| error.to_string())?,
        );
        let mut plan = contribution::extract_ui_layout(&self.world, &self.fonts, layout)
            .map_err(|error| error.to_string())?;
        self.router
            .style_plan(&self.world, &mut plan)
            .map_err(|error| error.to_string())?;
        let overlay = UiOverlay::new(plan).map_err(|error| error.to_string())?;
        host.apply(RetainedUpdate::Ui(Arc::new(overlay)))
            .map_err(|error| error.to_string())?;
        self.published_size = Some(self.size);
        Ok(())
    }
}

impl RetainedDriver for Reader {
    fn update(&mut self, host: &mut RetainedHost, _: &RetainedTick) -> Result<(), String> {
        self.publish(host)
    }

    fn event(
        &mut self,
        host: &mut RetainedEventHost<'_>,
        event: &RetainedEvent,
    ) -> Result<(), String> {
        #[cfg(target_os = "android")]
        self.handle_inbox_event(event)?;

        match event {
            RetainedEvent::Input(RetainedInput::Resized(size)) if self.size == *size => {}
            RetainedEvent::Accessibility(_) | RetainedEvent::Input(_) => {
                self.published_size = None;
            }
            _ => {}
        }

        match event {
            RetainedEvent::Accessibility(request) => {
                let layout = self.layout()?;
                let response = self
                    .router
                    .accessibility_action(&self.world, &layout, *request)
                    .map_err(|error| error.to_string())?;
                self.handle_response(response.actions, host)?;
            }
            RetainedEvent::Input(RetainedInput::Resized(size)) => {
                if self.size != *size {
                    self.size = *size;
                    if !size.contains(&0) {
                        self.apply_layout_mode()?;
                        self.refresh()?;
                    }
                }
            }
            RetainedEvent::Input(
                RetainedInput::PointerCancelled | RetainedInput::Focused(false),
            ) => {
                self.handle_pointer(PointerEvent::Cancel, host)?;
            }
            RetainedEvent::Input(input) => match input.simulation_action() {
                Some(worldrunner::simulation::InputAction::Pointer(pointer)) => {
                    self.handle_pointer(pointer, host)?;
                }
                _ => {
                    if let RetainedInput::Key {
                        key,
                        pressed,
                        repeat,
                        ..
                    } = input
                    {
                        self.handle_key(key, *pressed, *repeat, host)?;
                    }
                }
            },
            _ => {}
        }
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> Result<(), Box<dyn Error>> {
    run(ViewerStart::new()?, open_store()?, None)
}

#[cfg(target_os = "android")]
pub fn run_android(
    app: winit::platform::android::activity::AndroidApp,
) -> Result<(), Box<dyn Error>> {
    let directory = app
        .internal_data_path()
        .ok_or("Missing Android files directory")?;
    let inbox_directory = directory.join("inbox");
    let database_path = directory.join("reader.sqlite3");
    run(
        ViewerStart::android(app)?,
        store_at(&directory)?,
        Some((inbox_directory, database_path)),
    )
}

fn run(
    start: ViewerStart,
    store: Store,
    inbox_paths: Option<(PathBuf, PathBuf)>,
) -> Result<(), Box<dyn Error>> {
    let scene = empty_scene()?;
    let mut reader = Reader::new(store)?;
    let host = RetainedHost::new(scene, viewer_options())?;
    #[cfg(target_os = "android")]
    let mut host = host;
    #[cfg(target_os = "android")]
    if let Some((inbox_directory, database_path)) = inbox_paths {
        reader.enable_inbox(&mut host, inbox_directory, database_path)?;
    }
    #[cfg(not(target_os = "android"))]
    drop(inbox_paths);
    host.run(start, &mut reader)?;
    Ok(())
}

fn empty_scene() -> Result<RenderScene, Box<dyn Error>> {
    Ok(RenderScene::new(SceneParts {
        resources: SceneResources::new(Vec::new(), Vec::new())?,
        geometry: SceneGeometry::new(Vec::new(), Vec::new())?,
        terrain: None,
        effects: None,
    })?)
}

fn viewer_options() -> ViewerOptions {
    ViewerOptions {
        activity_reason: ActivityReason::default(),
        presentation_budget: PresentationBudget::default().into(),
        capture_pool: CapturePoolPolicy::default(),
        camera_convention: ViewConvention::RIGHT_HANDED,
        ssr: None,
        title: "skullfeed - Doomscroll productively".into(),
        window_size_unit: WindowSizeUnit::default(),
        window_mode: WindowMode::default(),
        size: WINDOW_SIZE,
        pose: CameraPose {
            eye_millimeters: [0, -5000, 2500],
            target_millimeters: [0, 0, 800],
        },
        camera: SceneCamera {
            vertical_fov_millidegrees: 60_000,
            near_plane_millimeters: 100,
            far_plane_millimeters: 100_000,
        },
        orbit: OrbitLimits {
            min_distance_millimeters: 100.0,
            max_distance_millimeters: 100_000.0,
            min_elevation_radians: -1.4,
            max_elevation_radians: 1.4,
        },
        shadows: None,
        frame_profile: FrameProfile::Hdr {
            samples: 1,
            tone_map: ToneMap::Clamp,
        },
        frames_in_flight: 2,
        gpu_timing: false,
        present_mode: PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        texture_tiers: None,
        adapter_callback: None,
        render_clock: worldrunner::scene::viewer::RenderClock::default(),
        game: worldrunner::scene::viewer::GameRendering::default(),
    }
}

fn create_root(world: &mut World) -> Result<ObjectHandle, Box<dyn Error>> {
    let root = world.create_object(ObjectDesc::default())?;
    world.add_component(
        root,
        ComponentDesc::RectTransform(RectTransform {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ONE,
            pivot: Vec2::ZERO,
            size_delta: Vec2::ZERO,
            anchored_position: Vec2::ZERO,
        }),
    )?;
    world.add_component(
        root,
        ComponentDesc::Canvas(Canvas {
            mode: CanvasMode::ScreenSpaceOverlay,
            ..Canvas::default()
        }),
    )?;
    Ok(root)
}

fn create_group(world: &mut World, root: ObjectHandle) -> Result<ObjectHandle, Box<dyn Error>> {
    let group = world.create_object(ObjectDesc::default())?;
    world.add_component(group, ComponentDesc::RectTransform(fill_rect()))?;
    world.set_parent(group, Some(root), ParentSpace::KeepLocal)?;
    Ok(group)
}

fn create_panel(
    world: &mut World,
    parent: ObjectHandle,
) -> Result<(ObjectHandle, ComponentHandle, ComponentHandle), Box<dyn Error>> {
    let object = world.create_object(ObjectDesc::default())?;
    let size = Vec2::new(870.0, 690.0);
    let rect = RectTransform {
        anchor_min: Vec2::new(0.63, 0.52),
        anchor_max: Vec2::new(0.63, 0.52),
        pivot: Vec2::splat(0.5),
        size_delta: size,
        anchored_position: Vec2::ZERO,
    };
    let rect = world.add_component(object, ComponentDesc::RectTransform(rect))?;
    world.set_parent(object, Some(parent), ParentSpace::KeepLocal)?;
    let geometry = panel_geometry(size, SURFACE)?;
    let renderer = world.add_component(
        object,
        ComponentDesc::CanvasRenderer(CanvasRenderer {
            geometry: Some(Arc::new(geometry)),
            ..CanvasRenderer::default()
        }),
    )?;
    Ok((object, rect, renderer))
}

fn fill_rect() -> RectTransform {
    RectTransform {
        anchor_min: Vec2::ZERO,
        anchor_max: Vec2::ONE,
        pivot: Vec2::ZERO,
        size_delta: Vec2::ZERO,
        anchored_position: Vec2::ZERO,
    }
}

fn create_rect(
    world: &mut World,
    parent: ObjectHandle,
    left: f32,
    right: f32,
    y: f32,
    height: f32,
) -> Result<ObjectHandle, Box<dyn Error>> {
    let object = world.create_object(ObjectDesc::default())?;
    world.add_component(
        object,
        ComponentDesc::RectTransform(RectTransform {
            anchor_min: Vec2::new(left, y),
            anchor_max: Vec2::new(right, y),
            pivot: Vec2::splat(0.5),
            size_delta: Vec2::new(0.0, height),
            anchored_position: Vec2::ZERO,
        }),
    )?;
    world.set_parent(object, Some(parent), ParentSpace::KeepLocal)?;
    Ok(object)
}

fn add_text_widget(
    world: &mut World,
    parent: ObjectHandle,
    text: &str,
    style: TextStyle,
    placement: WidgetPlacement,
) -> Result<(ObjectHandle, ComponentHandle), Box<dyn Error>> {
    let object = create_rect(
        world,
        parent,
        placement.left,
        placement.right,
        placement.y,
        placement.height,
    )?;
    let handle = world.add_component(
        object,
        ComponentDesc::Text(TextRun {
            text: text.into(),
            font_size: style.size,
            color: style.color,
            horizontal: HorizontalAlign::Left,
            vertical: VerticalAlign::Middle,
            rich_text: false,
            ..TextRun::new(style.font)
        }),
    )?;
    Ok((object, handle))
}

fn add_button_widget(
    world: &mut World,
    parent: ObjectHandle,
    label: &str,
    font: FontId,
    placement: WidgetPlacement,
) -> Result<ObjectHandle, Box<dyn Error>> {
    let object = create_rect(
        world,
        parent,
        placement.left,
        placement.right,
        placement.y,
        placement.height,
    )?;
    let size = Vec2::new(220.0, placement.height);
    let geometry = panel_geometry(size, BUTTON_SURFACE)?;
    world.add_component(
        object,
        ComponentDesc::CanvasRenderer(CanvasRenderer {
            geometry: Some(Arc::new(geometry)),
            ..CanvasRenderer::default()
        }),
    )?;
    world.add_component(
        object,
        ComponentDesc::Text(TextRun {
            text: label.into(),
            font_size: 15.0,
            color: BONE,
            horizontal: HorizontalAlign::Center,
            vertical: VerticalAlign::Middle,
            rich_text: false,
            ..TextRun::new(font)
        }),
    )?;
    Ok(object)
}

fn display_imported_text(fonts: &FontBook, font: FontId, text: &str) -> Result<String, String> {
    let mut run = TextRun::new(font);
    run.rich_text = false;
    text.clone_into(&mut run.text);
    match fonts.measure(&run, Vec2::splat(65_536.0)) {
        Ok(_) => Ok(text.to_owned()),
        Err(UiError::UnsupportedShaping(_) | UiError::MissingGlyph(_)) => {
            Ok(UNSUPPORTED_IMPORTED_CONTENT.to_owned())
        }
        Err(error) => Err(error.to_string()),
    }
}

fn text_handle(world: &World, object: ObjectHandle) -> Result<ComponentHandle, Box<dyn Error>> {
    world
        .published_components()
        .find(|component| {
            component.object == object && matches!(component.desc, ComponentDesc::Text(_))
        })
        .map(|component| component.handle)
        .ok_or_else(|| "text control was not published".into())
}

fn panel_geometry(size: Vec2, color: [f32; 4]) -> Result<UiGeometry, Box<dyn Error>> {
    let min = -size * 0.5;
    let max = size * 0.5;
    let positions = [
        ([min.x, min.y, 0.0], [0.0, 0.0]),
        ([max.x, min.y, 0.0], [1.0, 0.0]),
        ([max.x, max.y, 0.0], [1.0, 1.0]),
        ([min.x, max.y, 0.0], [0.0, 1.0]),
    ];
    let vertices = positions
        .into_iter()
        .map(|(position, uv)| UiVertex {
            position,
            normal: [0.0, 0.0, -1.0],
            uv,
            color,
            extra_uv: UiExtraUv::default(),
        })
        .collect();
    Ok(UiGeometry::new(vertices, vec![0, 1, 2, 2, 3, 0])?)
}

fn swipe_threshold_crossed(start: [f64; 2], end: [f64; 2]) -> bool {
    swipe_command(start, end).is_some()
}

fn swipe_command(start: [f64; 2], end: [f64; 2]) -> Option<Command> {
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    if dx.abs() >= 65.0 && dx.abs() >= 1.2 * dy.abs() {
        Some(if dx > 0.0 {
            Command::OpenMore
        } else {
            Command::SkipCurrent
        })
    } else if dy <= -74.0 && -dy >= 1.2 * dx.abs() {
        Some(Command::SaveCurrent)
    } else {
        None
    }
}

fn ui_key(key: &str) -> Option<UiKey> {
    match key {
        "tab" => Some(UiKey::Tab),
        "shift" => Some(UiKey::Shift),
        "enter" => Some(UiKey::Enter),
        "space" => Some(UiKey::Space),
        "arrowleft" => Some(UiKey::Left),
        "arrowright" => Some(UiKey::Right),
        "arrowup" => Some(UiKey::Up),
        "arrowdown" => Some(UiKey::Down),
        "home" => Some(UiKey::Home),
        "end" => Some(UiKey::End),
        _ => None,
    }
}

#[cfg(not(target_os = "android"))]
fn open_store() -> Result<Store, Box<dyn Error>> {
    let directory = std::env::var_os("SKULLFEED_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(|p| Path::new(&p).join("skullfeed")))
        .or_else(|| std::env::var_os("HOME").map(|p| Path::new(&p).join(".local/share/skullfeed")))
        .ok_or("No local storage directory")?;
    store_at(&directory)
}

fn store_at(directory: &Path) -> Result<Store, Box<dyn Error>> {
    std::fs::create_dir_all(directory)?;
    let mut store = Store::open(&directory.join("reader.sqlite3"))?;
    if let Some(path) = std::env::var_os("SKULLFEED_IMPORT") {
        store.import(&std::fs::read(path)?)?;
    } else if store.entries()?.is_empty() {
        store.import(include_bytes!("../../dev-docs/sample-edition.md"))?;
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::reading::plain_heading;
    use super::{
        display_imported_text, empty_scene, swipe_command, swipe_threshold_crossed, viewer_options,
        Action, Command, FontBook, PointerButton, PointerEvent, Reader, Store, UiAction, UiLimits,
        Vec2, UNSUPPORTED_IMPORTED_CONTENT,
    };
    use std::{
        error::Error,
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };
    use worldrunner::scene::viewer::RetainedHost;

    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn pointer_swipe_directions_match_deck_actions() {
        assert!(!swipe_threshold_crossed([200.0, 200.0], [210.0, 200.0]));
        assert!(swipe_threshold_crossed([200.0, 200.0], [270.0, 200.0]));
        assert!(matches!(
            swipe_command([200.0, 200.0], [280.0, 205.0]),
            Some(Command::OpenMore)
        ));
        assert!(matches!(
            swipe_command([200.0, 200.0], [120.0, 195.0]),
            Some(Command::SkipCurrent)
        ));
        assert!(matches!(
            swipe_command([200.0, 200.0], [204.0, 110.0]),
            Some(Command::SaveCurrent)
        ));
        assert!(swipe_command([200.0, 200.0], [200.0, 290.0]).is_none());
        assert!(swipe_command([200.0, 200.0], [240.0, 205.0]).is_none());
    }

    #[test]
    fn imported_text_with_unsupported_glyphs_uses_block_without_changing_source(
    ) -> Result<(), Box<dyn Error>> {
        let mut fonts = FontBook::new(UiLimits::default())?;
        let font =
            fonts.register(include_bytes!("../../assets/fonts/Lora_400Regular.ttf").to_vec())?;
        let supported = "A supported imported summary.";
        let imported = "An imported summary with an unsupported glyph 🦴.";

        assert_eq!(display_imported_text(&fonts, font, supported)?, supported);
        assert_eq!(
            display_imported_text(&fonts, font, imported)?,
            UNSUPPORTED_IMPORTED_CONTENT
        );
        assert_eq!(
            imported,
            "An imported summary with an unsupported glyph 🦴."
        );
        Ok(())
    }

    #[test]
    fn dynamic_labels_follow_visible_text() {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store
            .import(include_bytes!("../../dev-docs/sample-edition.md"))
            .unwrap();
        let mut reader = Reader::new(store).unwrap();
        reader.refresh().unwrap();
        let title = reader
            .world
            .component(reader.labels["DECK_TITLE"])
            .unwrap()
            .object;
        assert_eq!(
            reader.router.semantics[&title].label.as_deref(),
            Some("Cadillac Desert - Marc Reisner (1986)")
        );
        reader
            .set_button_label("READER_SAVE", "[ UNSAVE ]")
            .unwrap();
        let button = reader.button_object("READER_SAVE").unwrap();
        assert_eq!(
            reader.router.semantics[&button].label.as_deref(),
            Some("[ UNSAVE ]")
        );
    }

    #[test]
    fn idle_updates_do_not_republish_the_reader_overlay() {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store
            .import(include_bytes!("../../dev-docs/sample-edition.md"))
            .unwrap();
        let mut reader = Reader::new(store).unwrap();
        let mut host = RetainedHost::new(empty_scene().unwrap(), viewer_options()).unwrap();

        reader.publish(&mut host).unwrap();
        let published = host.accepted_generation();
        reader.publish(&mut host).unwrap();
        assert_eq!(host.accepted_generation(), published);

        reader.refresh().unwrap();
        reader.publish(&mut host).unwrap();
        let refreshed = host.accepted_generation();
        assert!(refreshed > published);
        reader.publish(&mut host).unwrap();
        assert_eq!(host.accepted_generation(), refreshed);
    }

    #[test]
    fn compact_layout_reflows_deck_actions_to_full_width() {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store
            .import(include_bytes!("../../dev-docs/sample-edition.md"))
            .unwrap();
        let mut reader = Reader::new(store).unwrap();
        reader.size = [540, 960];
        reader.apply_layout_mode().unwrap();

        let layout = reader.layout().unwrap();
        for key in ["OPEN", "SKIP", "SAVE", "MORE"] {
            let object = reader.button_object(key).unwrap();
            let rect = layout
                .rect(object)
                .expect("deck action has a resolved rectangle");
            assert!(
                rect.size.x >= 480.0,
                "{key} should use the compact content width"
            );
        }
        let title = reader
            .world
            .component(reader.labels["DECK_TITLE"])
            .unwrap()
            .object;
        assert!(layout.rect(title).unwrap().size.x >= 480.0);
    }

    #[test]
    fn compact_layout_restores_desktop_placements_after_resize() {
        let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
        store
            .import(include_bytes!("../../dev-docs/sample-edition.md"))
            .unwrap();
        let mut reader = Reader::new(store).unwrap();
        reader.size = [540, 960];
        reader.apply_layout_mode().unwrap();
        reader.size = [1400, 900];
        reader.apply_layout_mode().unwrap();

        let layout = reader.layout().unwrap();
        let open = reader.button_object("OPEN").unwrap();
        assert!(layout.rect(open).unwrap().size.x < 300.0);
    }

    #[test]
    fn plain_heading_removes_markdown_heading_prefix() {
        assert_eq!(plain_heading("### A deeper section"), "A deeper section");
        assert_eq!(plain_heading("No heading marker"), "No heading marker");
    }

    #[test]
    fn router_pointer_hits_undo_and_open_in_the_reader_world() {
        let database = std::env::temp_dir().join(format!(
            "skullfeed-ui-router-{}-{}.sqlite3",
            std::process::id(),
            NEXT_DATABASE.fetch_add(1, Ordering::Relaxed),
        ));
        let mut store = Store::open(&database).expect("create test store");
        store
            .import(include_bytes!("../../dev-docs/sample-edition.md"))
            .expect("import sample edition");
        let mut reader = Reader::new(store).expect("construct actual reader world");
        let layout = reader.layout().expect("resolve reader UI layout");

        for key in ["UNDO", "OPEN"] {
            let object = reader.button_object(key).expect("button exists");
            let rect = layout.rect(object).expect("button has a resolved UI rect");
            let corners = rect.screen_corners.expect("button is on screen");
            let point = corners.iter().fold(Vec2::ZERO, |sum, corner| sum + *corner) / 4.0;
            let position = [
                f64::from(point.x),
                f64::from(layout.viewport.y) - f64::from(point.y),
            ];
            println!("{key} hit center in {:?}: {position:?}", layout.viewport);

            reader
                .router
                .pointer(&reader.world, &layout, PointerEvent::Moved(position))
                .expect("move pointer to button");
            reader
                .router
                .pointer(
                    &reader.world,
                    &layout,
                    PointerEvent::Button {
                        button: PointerButton::Left,
                        pressed: true,
                    },
                )
                .expect("press button");
            let response = reader
                .router
                .pointer(
                    &reader.world,
                    &layout,
                    PointerEvent::Button {
                        button: PointerButton::Left,
                        pressed: false,
                    },
                )
                .expect("release button");
            assert!(
                response
                    .actions
                    .iter()
                    .any(|action| matches!(action, UiAction::Activated { object: hit } if *hit == object)),
                "UiRouter did not activate {key} at its actual resolved layout center: {position:?}"
            );
        }

        drop(reader);
        fs::remove_file(database).expect("remove test database");
    }

    #[test]
    fn resume_reopens_saved_page_and_more_stays_targeted_without_marking_read(
    ) -> Result<(), Box<dyn Error>> {
        let database = std::env::temp_dir().join(format!(
            "skullfeed-reader-resume-{}-{}.sqlite3",
            std::process::id(),
            NEXT_DATABASE.fetch_add(1, Ordering::Relaxed),
        ));
        let paragraph =
            "A café résumé paragraph that wraps across the reader and keeps its UTF-8 anchor. ";
        let summary = paragraph.repeat(40);
        let continuation = paragraph.repeat(35);
        let edition = format!(
            "# Resume edition 1\n\n## 1. Queue entry\n\nA short summary.\n\n### More\n\nQueue continuation.\n\n## 2. Target entry\n\n{summary}\n\n### Targeted More\n\n{continuation}\n"
        );
        let mut store = Store::open(&database)?;
        store.import(edition.as_bytes())?;
        let target_id = store.entries()?[1].id.clone();
        store.apply(&target_id, Action::Open)?;
        let revised_edition = edition.replacen("A short summary.", "An updated short summary.", 1);
        store.import(revised_edition.as_bytes())?;
        let mut reader = Reader::new(store)?;
        reader.size = [540, 960];
        reader.apply_layout_mode()?;
        reader.open_entry(target_id.clone(), super::Page::Library, false)?;
        assert!(reader.reading_pages.len() > 1);
        assert!(
            !reader
                .reader_entry()?
                .expect("target entry remains open")
                .read
        );

        reader.navigate_reader_page(true)?;
        let saved = reader
            .reading_position
            .clone()
            .expect("navigated page has a document anchor");
        assert_eq!(saved.occurrence_id, target_id);
        assert_eq!(saved.revision, 2);
        assert!(saved.utf8_offset > 0);
        drop(reader);

        let store = Store::open(&database)?;
        let mut reader = Reader::new(store)?;
        reader.size = [540, 960];
        reader.apply_layout_mode()?;
        reader.open_entry(target_id.clone(), super::Page::Library, false)?;
        assert_eq!(reader.reading_position.as_ref(), Some(&saved));
        assert!(!reader.show_more);

        reader.open_more()?;
        assert_eq!(reader.entry_id.as_deref(), Some(target_id.as_str()));
        assert!(reader.show_more);
        assert_eq!(
            reader.reading_pages[reader.reading_page].part,
            crate::data::DocumentPart::More
        );
        assert!(reader.reading_pages[reader.reading_page]
            .content
            .starts_with("Targeted More"));
        assert!(reader.store.events()?.iter().any(|event| {
            event.entry_id == target_id
                && event.kind == crate::data::EventKind::Action(Action::More)
        }));
        assert!(
            !reader
                .reader_entry()?
                .expect("target entry remains open")
                .read
        );

        drop(reader);
        fs::remove_file(database)?;
        Ok(())
    }
}
