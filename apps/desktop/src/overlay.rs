//! A click-through layer surface. No toplevel, activation or keyboard focus.
use anyhow::Result;
use cairo::{Context, Format, ImageSurface, LinearGradient};
use dipper_core::dictation::DictationSnapshot;
use rustix::fs::{MemfdFlags, memfd_create};
use std::{
    f64::consts::PI,
    fs::File,
    os::{fd::AsFd, unix::fs::FileExt},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

const WIDTH: i32 = 156;
const HEIGHT: i32 = 42;
const SCALE: i32 = 2;
const STRIDE: i32 = WIDTH * SCALE * 4;
const SIZE: i32 = STRIDE * HEIGHT * SCALE;

pub fn listen(mut state: watch::Receiver<DictationSnapshot>, levels: watch::Receiver<f32>) {
    // Keep compositor I/O off both the capture and UI threads.
    if let Err(error) = std::thread::Builder::new()
        .name("recording-pill".into())
        .spawn(move || {
            let mut previous = None;
            while tauri::async_runtime::block_on(state.changed()).is_ok() {
                let snapshot = state.borrow_and_update().clone();
                if snapshot.recording && previous != Some(snapshot.generation) {
                    previous = Some(snapshot.generation);
                    if let Err(error) = show(&state, snapshot.generation, &levels) {
                        eprintln!("Feder recording overlay unavailable: {error:#}");
                    }
                }
            }
        })
    {
        eprintln!("Feder recording overlay unavailable: {error}");
    }
}

#[derive(Default)]
struct Pill {
    configured: bool,
    closed: bool,
    in_use: [bool; 3],
}

delegate_noop!(Pill: ignore wl_compositor::WlCompositor);
delegate_noop!(Pill: ignore wl_surface::WlSurface);
delegate_noop!(Pill: ignore wl_region::WlRegion);
delegate_noop!(Pill: ignore wl_shm::WlShm);
delegate_noop!(Pill: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Pill: ignore shell::ZwlrLayerShellV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Pill {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for Pill {
    fn event(
        state: &mut Self,
        surface: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure { serial, .. } => {
                surface.ack_configure(serial);
                state.configured = true;
            }
            layer::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for Pill {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.in_use[*index] = false;
    }
}

fn show(
    state: &watch::Receiver<DictationSnapshot>,
    generation: u64,
    levels: &watch::Receiver<f32>,
) -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Pill>(&connection)?;
    let q = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&q, 3..=4, ())?;
    let shell: shell::ZwlrLayerShellV1 = globals.bind(&q, 1..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&q, 1..=1, ())?;
    let surface = compositor.create_surface(&q, ());
    surface.set_buffer_scale(SCALE);
    let empty = compositor.create_region(&q, ());
    surface.set_input_region(Some(&empty));
    empty.destroy();
    let role = shell.get_layer_surface(
        &surface,
        None,
        shell::Layer::Overlay,
        "dipper-recording".into(),
        &q,
        (),
    );
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
    role.set_anchor(layer::Anchor::Bottom);
    role.set_margin(0, 0, 24, 0);
    role.set_size(WIDTH as u32, HEIGHT as u32);
    surface.commit();

    let mut pill = Pill::default();
    let file = File::from(memfd_create("dipper-wave", MemfdFlags::CLOEXEC)?);
    let bytes = SIZE * pill.in_use.len() as i32;
    file.set_len(bytes as u64)?;
    let pool = shm.create_pool(file.as_fd(), bytes, &q, ());
    let buffers: Vec<_> = (0..pill.in_use.len())
        .map(|i| {
            pool.create_buffer(
                i as i32 * SIZE,
                WIDTH * SCALE,
                HEIGHT * SCALE,
                STRIDE,
                wl_shm::Format::Argb8888,
                &q,
                i,
            )
        })
        .collect();
    pool.destroy();

    let start = Instant::now();
    let mut amplitude = 0.0;
    loop {
        queue.roundtrip(&mut pill)?;
        let current = state.borrow().clone();
        if pill.closed
            || !current.recording
            || current.generation != generation
            || state.has_changed().is_err()
        {
            break;
        }
        if pill.configured
            && let Some(i) = pill.in_use.iter().position(|used| !used)
        {
            let target = f64::from(*levels.borrow()).clamp(0.0, 1.0);
            amplitude += (target - amplitude) * if target > amplitude { 0.55 } else { 0.23 };
            let mut image = draw(amplitude, start.elapsed().as_secs_f64())?;
            file.write_all_at(&image.data()?, i as u64 * SIZE as u64)?;
            pill.in_use[i] = true;
            surface.attach(Some(&buffers[i]), 0, 0);
            surface.damage(0, 0, WIDTH, HEIGHT);
            surface.commit();
            connection.flush()?;
        }
        std::thread::sleep(Duration::from_millis(32));
    }
    role.destroy();
    surface.destroy();
    connection.flush()?;
    Ok(())
}

fn draw(level: f64, seconds: f64) -> Result<ImageSurface> {
    let image = ImageSurface::create(Format::ARgb32, WIDTH * SCALE, HEIGHT * SCALE)?;
    let c = Context::new(&image)?;
    c.scale(SCALE.into(), SCALE.into());
    c.arc(135., 21., 20., -PI / 2., PI / 2.);
    c.arc(21., 21., 20., PI / 2., 1.5 * PI);
    c.close_path();
    c.set_source_rgba(0.08, 0.08, 0.08, 0.97);
    c.fill_preserve()?;
    c.set_source_rgba(1., 1., 1., 0.28);
    c.set_line_width(1.);
    c.stroke()?;
    c.arc(21., 21., 4., 0., 2. * PI);
    c.set_source_rgb(1., 0.42, 0.39);
    c.fill()?;
    let spectrum = LinearGradient::new(36., 0., 139., 0.);
    spectrum.add_color_stop_rgb(0., 0.08, 0.87, 0.81);
    spectrum.add_color_stop_rgb(0.55, 0.54, 0.65, 1.);
    spectrum.add_color_stop_rgb(1., 0.79, 0.57, 1.);
    c.set_source(&spectrum)?;
    for strand in [-1.0, -0.55, 0.55, 1.0] {
        for i in 0..=104 {
            let x = i as f64 / 104.;
            let y = (PI * x).sin().powi(2) * (6. * PI * x - seconds * 5.).sin();
            c.line_to(36. + i as f64, 21. + strand * (1.5 + 13. * level) * y);
        }
        c.stroke()?;
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_reacts_to_volume_and_time_without_filling_the_corners() {
        let pixels = |level, time| draw(level, time).unwrap().data().unwrap().to_vec();
        let quiet = pixels(0., 0.);
        let loud = pixels(1., 0.);
        assert_eq!(&quiet[..4], &[0; 4]);
        assert_ne!(quiet, loud);
        assert_ne!(loud, pixels(1., 0.3));
    }

    #[test]
    #[ignore = "shows a recording pill on a live Wayland desktop"]
    fn wayland_recording_cycle() {
        let (tx, state) = watch::channel(DictationSnapshot {
            recording: true,
            generation: 1,
            ..Default::default()
        });
        let (audio, levels) = watch::channel(0.);
        let worker = std::thread::spawn(move || {
            for i in 0..40 {
                audio.send((i as f32 * 0.16).sin().abs()).unwrap();
                std::thread::sleep(Duration::from_millis(45));
            }
            tx.send_modify(|s| s.recording = false);
        });
        show(&state, 1, &levels).unwrap();
        assert!(!state.borrow().recording);
        worker.join().unwrap();
    }
}
