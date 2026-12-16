use super::{empty_scene, viewer_options, Page, Reader, WINDOW_SIZE};
use crate::data::Store;
use std::{
    collections::HashSet,
    error::Error,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use worldrunner::scene::{
    gpu::offscreen::RgbaImage,
    viewer::{
        CaptureJitter, CaptureOutput, RetainedCaptureOutcome, RetainedCaptureRecipe,
        RetainedDriver, RetainedEvent, RetainedEventHost, RetainedHost, RetainedTick,
    },
};

const COMPACT_SIZE: [u32; 2] = [720, 1280];
const CAPTURE_BUDGET: u64 = 64 * 1024 * 1024;
const SAMPLE_EDITION: &[u8] = include_bytes!("../../../dev-docs/sample-edition.md");

/// Captures the live Reader through RD's retained windowless renderer and writes PPM evidence.
/// The output directory must not already exist.
pub fn verify_offscreen(output: impl AsRef<Path>) -> Result<(), Box<dyn Error>> {
    let output = output.as_ref();
    fs::create_dir(output)?;

    let mut store = Store::open(Path::new(":memory:"))?;
    store.import(SAMPLE_EDITION)?;
    let reader = Reader::new(store)?;
    let entry_id = reader
        .store
        .entries()?
        .into_iter()
        .next()
        .map(|entry| entry.id)
        .ok_or_else(|| io::Error::other("sample edition contains no Reader entry"))?;

    let mut options = viewer_options();
    options.size = WINDOW_SIZE;
    let host = RetainedHost::new(empty_scene()?, options)?;
    let images = Arc::new(Mutex::new(Vec::new()));
    let mut driver = AcceptanceDriver::new(reader, entry_id, Arc::clone(&images));
    let mut session = host.windowless(&mut driver, None)?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut compact_resize_sent = false;
    while image_count(&images)? < 3 {
        if image_count(&images)? == 2 && !compact_resize_sent {
            session.resize(COMPACT_SIZE)?;
            compact_resize_sent = true;
        }
        session.frame()?;
        session.poll()?;
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "RD windowless Reader capture did not complete within 300 seconds",
            )
            .into());
        }
        std::thread::yield_now();
    }
    session.shutdown()?;
    drop(session);

    let images = std::mem::take(
        &mut *images
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?,
    );
    let [deck, reader, compact_reader] = images
        .try_into()
        .map_err(|_| io::Error::other("RD acceptance did not produce all three Reader captures"))?;
    validate_image(&deck, WINDOW_SIZE, "deck")?;
    validate_image(&reader, WINDOW_SIZE, "reader")?;
    validate_image(&compact_reader, COMPACT_SIZE, "compact reader")?;
    if differing_pixels(&deck, &reader) < 100 {
        return Err(io::Error::other("deck and Reader captures are visually identical").into());
    }
    if differing_pixels(&reader, &compact_reader) < 100 {
        return Err(
            io::Error::other("desktop and compact Reader layouts are visually identical").into(),
        );
    }

    write_ppm(&output.join("deck.ppm"), &deck)?;
    write_ppm(&output.join("reader.ppm"), &reader)?;
    write_ppm(&output.join("reader-compact.ppm"), &compact_reader)?;
    println!(
        "RD offscreen acceptance passed: {}x{} deck, {}x{} Reader, {}x{} compact Reader",
        deck.viewport.width,
        deck.viewport.height,
        reader.viewport.width,
        reader.viewport.height,
        compact_reader.viewport.width,
        compact_reader.viewport.height,
    );
    Ok(())
}

struct AcceptanceDriver {
    reader: Reader,
    entry_id: String,
    capture_id: Option<u64>,
    images: Arc<Mutex<Vec<RgbaImage>>>,
}

impl AcceptanceDriver {
    fn new(reader: Reader, entry_id: String, images: Arc<Mutex<Vec<RgbaImage>>>) -> Self {
        Self {
            reader,
            entry_id,
            capture_id: None,
            images,
        }
    }

    fn request_capture(&mut self, host: &mut RetainedHost) -> Result<(), String> {
        let recipe = RetainedCaptureRecipe::new(
            1,
            1,
            CaptureJitter::None,
            false,
            vec![CaptureOutput::Srgb8],
            CAPTURE_BUDGET,
        )
        .map_err(|error| error.to_string())?;
        let generation = host.accepted_generation();
        let id = host
            .request_capture_recipe(generation, recipe)
            .map_err(|error| error.to_string())?;
        self.capture_id = Some(id);
        Ok(())
    }

    fn show_reader_page(&mut self) -> Result<(), String> {
        self.reader
            .set_page(Page::Reader)
            .map_err(|error| error.to_string())?;
        self.reader.origin_page = Page::Deck;
        self.reader.entry_id = Some(self.entry_id.clone());
        self.reader.refresh()
    }
}

impl RetainedDriver for AcceptanceDriver {
    fn update(&mut self, host: &mut RetainedHost, tick: &RetainedTick) -> Result<(), String> {
        RetainedDriver::update(&mut self.reader, host, tick)?;
        if self.capture_id.is_none()
            && image_count(&self.images).map_err(|error| error.to_string())? < 3
        {
            self.request_capture(host)?;
        }
        Ok(())
    }

    fn event(
        &mut self,
        host: &mut RetainedEventHost<'_>,
        event: &RetainedEvent,
    ) -> Result<(), String> {
        RetainedDriver::event(&mut self.reader, host, event)?;
        let RetainedEvent::Capture { id, outcome, .. } = event else {
            return Ok(());
        };
        if self.capture_id != Some(*id) {
            return Err(format!("received unexpected RD capture id {id}"));
        }
        let image = match outcome {
            RetainedCaptureOutcome::RecipeCompleted { products, .. } => products
                .srgb8
                .clone()
                .ok_or_else(|| "RD capture omitted requested sRGB output".to_owned())?,
            RetainedCaptureOutcome::Completed { .. } => {
                return Err("RD returned a plain capture for a recipe request".into());
            }
            RetainedCaptureOutcome::Cancelled => {
                return Err("RD cancelled the offscreen Reader capture".into());
            }
        };
        self.capture_id = None;
        let count = {
            let mut images = self.images.lock().map_err(|error| error.to_string())?;
            images.push(image);
            images.len()
        };
        if count == 1 {
            self.show_reader_page()?;
        }
        Ok(())
    }
}

fn image_count(images: &Mutex<Vec<RgbaImage>>) -> io::Result<usize> {
    images
        .lock()
        .map(|images| images.len())
        .map_err(|error| io::Error::other(error.to_string()))
}

fn validate_image(image: &RgbaImage, expected: [u32; 2], label: &str) -> io::Result<()> {
    let expected_len = usize::try_from(expected[0])
        .ok()
        .and_then(|width| width.checked_mul(usize::try_from(expected[1]).ok()?))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| io::Error::other("expected image extent overflows host memory"))?;
    if [image.viewport.width, image.viewport.height] != expected
        || image.pixels.len() != expected_len
    {
        return Err(io::Error::other(format!(
            "{label} capture has invalid extent or RGBA byte length"
        )));
    }
    let mut colors = HashSet::new();
    for pixel in image.pixels.as_chunks::<4>().0 {
        colors.insert([pixel[0], pixel[1], pixel[2]]);
        if colors.len() >= 32 {
            break;
        }
    }
    if colors.len() < 8 {
        return Err(io::Error::other(format!(
            "{label} capture is flat or blank ({:?} RGB colors)",
            colors.len()
        )));
    }
    Ok(())
}

fn differing_pixels(left: &RgbaImage, right: &RgbaImage) -> usize {
    if left.viewport != right.viewport {
        return left.pixels.len().min(right.pixels.len());
    }
    left.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(right.pixels.as_chunks::<4>().0.iter())
        .filter(|(left, right)| left[..3] != right[..3])
        .count()
}

fn write_ppm(path: &Path, image: &RgbaImage) -> io::Result<()> {
    let mut file = File::options().write(true).create_new(true).open(path)?;
    writeln!(
        file,
        "P6\n{} {}\n255",
        image.viewport.width, image.viewport.height
    )?;
    for pixel in image.pixels.as_chunks::<4>().0 {
        file.write_all(&pixel[..3])?;
    }
    Ok(())
}
