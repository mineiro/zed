use std::{
    fs::File,
    io::Write as _,
    os::fd::{AsFd as _, FromRawFd as _, OwnedFd},
};

use wayland_client::{
    QueueHandle,
    protocol::{wl_buffer, wl_shm, wl_surface},
};

use super::client::{Globals, WaylandClientStatePtr};

const PAGE_WIDTH: f32 = 26.0;
const PAGE_HEIGHT: f32 = 32.0;
const FOLD: f32 = 8.0;
const STACK_STEP: f32 = 3.0;
const STACK_MAX: usize = 3;
const OUTLINE: f32 = 1.25;

const PAPER: [f32; 3] = [0.984, 0.980, 0.965];
const FOLD_SHADE: [f32; 3] = [0.894, 0.874, 0.824];
const INK: [f32; 3] = [0.227, 0.220, 0.200];

pub(crate) struct DragIcon {
    pub surface: wl_surface::WlSurface,
    buffer: wl_buffer::WlBuffer,
    // A transparent pixel: not every compositor maps a drag icon again after a null buffer.
    blank: Option<wl_buffer::WlBuffer>,
    scale: i32,
}

impl DragIcon {
    pub fn create(
        globals: &Globals,
        qh: &QueueHandle<WaylandClientStatePtr>,
        count: usize,
        scale: i32,
        can_hide: bool,
    ) -> Option<Self> {
        let scale = scale.max(1);
        let (width, height, pixels) = draw(count, scale);
        let buffer = create_buffer(globals, qh, width, height, &pixels)?;
        let blank = can_hide
            .then(|| create_buffer(globals, qh, 1, 1, &[0; 4]))
            .flatten();
        Some(Self {
            surface: globals.compositor.create_surface(qh, ()),
            buffer,
            blank,
            scale,
        })
    }

    pub fn can_hide(&self) -> bool {
        self.blank.is_some()
    }

    // A buffer can only be attached once `start_drag` has given the surface its role.
    pub fn set_visible(&self, visible: bool) {
        let (buffer, scale) = match &self.blank {
            Some(blank) if !visible => (blank, 1),
            _ => (&self.buffer, self.scale),
        };
        self.surface.set_buffer_scale(scale);
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.surface.commit();
    }

    pub fn destroy(self) {
        self.surface.destroy();
        self.buffer.destroy();
        if let Some(blank) = self.blank {
            blank.destroy();
        }
    }
}

fn create_buffer(
    globals: &Globals,
    qh: &QueueHandle<WaylandClientStatePtr>,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Option<wl_buffer::WlBuffer> {
    let mut file = File::from(memfd()?);
    file.write_all(pixels).ok()?;
    let pool = globals
        .shm
        .create_pool(file.as_fd(), pixels.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        width as i32 * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    Some(buffer)
}

fn memfd() -> Option<OwnedFd> {
    // SAFETY: the name is a NUL-terminated literal; the returned descriptor is
    // checked and then owned exactly once.
    let fd = unsafe { libc::memfd_create(c"gpui-drag-icon".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` was just created and is owned by no one else.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

// Premultiplied ARGB8888, stored little-endian as B, G, R, A.
fn draw(count: usize, scale: i32) -> (u32, u32, Vec<u8>) {
    let pages = count.clamp(1, STACK_MAX);
    let stack = STACK_STEP * (pages - 1) as f32;
    let scale = scale as f32;
    let width = ((PAGE_WIDTH + stack + OUTLINE) * scale).ceil() as u32;
    let height = ((PAGE_HEIGHT + stack + OUTLINE) * scale).ceil() as u32;
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    const SAMPLES: usize = 4;
    for py in 0..height {
        for px in 0..width {
            let mut color = [0.0_f32; 4];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / scale;
                    let mut sample = None;
                    for page in (0..pages).rev() {
                        let offset = STACK_STEP * page as f32;
                        if let Some(rgb) = page_at(x - offset, y - offset) {
                            sample = Some(rgb);
                        }
                    }
                    if let Some(rgb) = sample {
                        color[0] += rgb[0];
                        color[1] += rgb[1];
                        color[2] += rgb[2];
                        color[3] += 1.0;
                    }
                }
            }
            let n = (SAMPLES * SAMPLES) as f32;
            let at = ((py * width + px) * 4) as usize;
            pixels[at] = (color[2] / n * 255.0).round() as u8;
            pixels[at + 1] = (color[1] / n * 255.0).round() as u8;
            pixels[at + 2] = (color[0] / n * 255.0).round() as u8;
            pixels[at + 3] = (color[3] / n * 255.0).round() as u8;
        }
    }
    (width, height, pixels)
}

fn page_at(x: f32, y: f32) -> Option<[f32; 3]> {
    let (w, h, f, t) = (PAGE_WIDTH, PAGE_HEIGHT, FOLD, OUTLINE);
    if x < 0.0 || y < 0.0 || x >= w || y >= h {
        return None;
    }
    // The folded corner is cut away above the diagonal from (w - f, 0) to (w, f).
    let diagonal = x - (w - f) - y;
    if diagonal > 0.0 {
        return None;
    }
    let on_edge = x < t || y < t || x >= w - t || y >= h - t || diagonal > -t * 1.414;
    let in_fold = x >= w - f && y < f;
    let on_fold_edge = in_fold && (x < w - f + t || y >= f - t);
    if on_edge || on_fold_edge {
        Some(INK)
    } else if in_fold {
        Some(FOLD_SHADE)
    } else {
        Some(PAPER)
    }
}
