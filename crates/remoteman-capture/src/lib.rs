//! Linux screen capture: a PipeWire stream (a Mutter or portal screencast) that takes DMA-BUFs only and hands each one, untouched, to a callback on
//! the PipeWire thread. The buffer is only valid during the callback: the compositor reuses it
//! afterwards.

use anyhow::{Context, Result};
pub use pipewire::channel::{Receiver as QuitReceiver, Sender as QuitSender, channel as quit_channel};
use pipewire as pw;
use pw::spa;

mod syncobj;
pub mod wayland;

// PipeWire 1.2 / 1.6 explicit-sync SPA constants and struct, written out so builds against older
// libpipewire headers (such as the Ubuntu 24.04 LTS AppImage container, PipeWire 1.0.5) still
// compile and speak explicit sync when run against PipeWire 1.2+ / 1.6+ / Mutter 51.2.
const SPA_META_SYNC_TIMELINE: u32 = 9;
const SPA_DATA_SYNCOBJ: u32 = 5;
const SPA_PARAM_BUFFERS_META_TYPE: u32 = 7;
const SPA_POD_PROP_FLAG_DROP: u32 = 1 << 5;
const SPA_PARAM_META_FEATURES: u32 = 3;
const SPA_META_FEATURE_SYNC_TIMELINE_RELEASE: u32 = 1;
const SPA_META_SYNC_TIMELINE_UNSCHEDULED_RELEASE: u32 = 1;

#[repr(C)]
struct SpaMetaSyncTimeline {
    flags: u32,
    padding: u32,
    acquire_point: u64,
    release_point: u64,
}


/// One frame as the compositor made it.
pub struct RawFrame {
    pub fd: i32,
    pub modifier: u64,
    pub offset: u32,
    pub stride: u32,
    pub width: u32,
    pub height: u32,
}

/// The cursor, as the compositor reports it alongside the picture.
pub struct Cursor {
    /// False: it isn't on this screen.
    pub on_screen: bool,
    /// In the picture's pixels.
    pub x: i32,
    pub y: i32,
    /// Set when the shape changed.
    pub shape: Option<CursorShape>,
}

/// A cursor image: premultiplied RGBA, rows top to bottom. Zero size: no cursor is shown.
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub rgba: Vec<u8>,
}

/// The largest cursor image asked for, as Mutter offers it.
const CURSOR_MAX: usize = 384;
/// The cursor image KWin offers, and takes nothing else (6.8.3).
const CURSOR_KWIN: usize = 256;

fn cursor_meta_size_for(side: usize) -> usize {
    std::mem::size_of::<spa::sys::spa_meta_cursor>() + std::mem::size_of::<spa::sys::spa_meta_bitmap>() + side * side * 4
}

fn cursor_meta_size() -> usize {
    cursor_meta_size_for(CURSOR_MAX)
}

/// Read the cursor metadata of a buffer using its actual negotiated `meta_size` bytes.
/// SAFETY: `base` must point to at least `meta_size` readable bytes of `SPA_META_Cursor`.
unsafe fn read_cursor(base: *const u8, meta_size: usize) -> Cursor {
    if base.is_null() || meta_size < std::mem::size_of::<spa::sys::spa_meta_cursor>() {
        return Cursor { on_screen: false, x: 0, y: 0, shape: None };
    }
    let m = unsafe { std::ptr::read_unaligned(base as *const spa::sys::spa_meta_cursor) };
    if m.id == 0 {
        return Cursor { on_screen: false, x: 0, y: 0, shape: None };
    }
    let mut shape = None;
    let bmp_off = m.bitmap_offset as usize;
    let bmp_hdr = std::mem::size_of::<spa::sys::spa_meta_bitmap>();
    if bmp_off >= std::mem::size_of::<spa::sys::spa_meta_cursor>()
        && bmp_off.checked_add(bmp_hdr).is_some_and(|end| end <= meta_size)
    {
        let bitmap = unsafe { std::ptr::read_unaligned(base.add(bmp_off) as *const spa::sys::spa_meta_bitmap) };
        let (w, h) = (bitmap.size.width as usize, bitmap.size.height as usize);
        if w == 0 || h == 0 {
            shape = Some(CursorShape { width: 0, height: 0, hot_x: 0, hot_y: 0, rgba: Vec::new() });
        } else if w <= CURSOR_MAX && h <= CURSOR_MAX && bitmap.stride > 0 {
            let stride = bitmap.stride as usize;
            let row_bytes = w.saturating_mul(4);
            let start = bmp_off.checked_add(bitmap.offset as usize);
            let end = start
                .and_then(|s| stride.checked_mul(h - 1).and_then(|o| s.checked_add(o)))
                .and_then(|last| last.checked_add(row_bytes));
            if stride >= row_bytes && end.is_some_and(|e| e <= meta_size) {
                let start = start.unwrap();
                let mut rgba = Vec::with_capacity(w * h * 4);
                let is_bgra = bitmap.format == spa::sys::SPA_VIDEO_FORMAT_BGRA
                    || bitmap.format == spa::sys::SPA_VIDEO_FORMAT_BGRx;
                for row in 0..h {
                    let src = unsafe { std::slice::from_raw_parts(base.add(start + row * stride), row_bytes) };
                    if is_bgra {
                        for px in src.chunks_exact(4) {
                            let a = if bitmap.format == spa::sys::SPA_VIDEO_FORMAT_BGRx { 255 } else { px[3] };
                            rgba.extend_from_slice(&[px[2], px[1], px[0], a]);
                        }
                    } else {
                        rgba.extend_from_slice(src);
                    }
                }
                shape = Some(CursorShape { width: w as u32, height: h as u32, hot_x: m.hotspot.x, hot_y: m.hotspot.y, rgba });
            }
        }
    }
    Cursor { on_screen: true, x: m.position.x, y: m.position.y, shape }
}

/// The Meta param asking for cursor metadata on every buffer.
fn cursor_meta_param() -> Result<Vec<u8>> {
    use spa::pod::{Property, PropertyFlags, Value};
    serialize(spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa::sys::SPA_PARAM_Meta,
        properties: vec![
            Property { key: spa::sys::SPA_PARAM_META_type, flags: PropertyFlags::empty(), value: Value::Id(spa::utils::Id(spa::sys::SPA_META_Cursor)) },
            // Mutter's size or KWin's, whichever the compositor offers.
            Property {
                key: spa::sys::SPA_PARAM_META_size,
                flags: PropertyFlags::empty(),
                value: Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Enum { default: cursor_meta_size() as i32, alternatives: vec![cursor_meta_size() as i32, cursor_meta_size_for(CURSOR_KWIN) as i32] },
                ))),
            },
        ],
    })
}

/// The key and value pairs of a Tag param.
fn read_tags(param: &spa::pod::Pod) -> Vec<(String, String)> {
    use spa::pod::Value;
    let mut out = Vec::new();
    let Ok((_, Value::Object(object))) = spa::pod::deserialize::PodDeserializer::deserialize_any_from(param.as_bytes()) else { return out };
    for p in object.properties {
        if p.key != spa::sys::SPA_PARAM_TAG_info {
            continue;
        }
        if let Value::Struct(items) = p.value {
            // An item count, then keys and values in turn.
            let mut strings = items.into_iter().skip(1).filter_map(|v| if let Value::String(s) = v { Some(s) } else { None });
            while let (Some(k), Some(v)) = (strings.next(), strings.next()) {
                out.push((k, v));
            }
        }
    }
    out
}

pub enum Event<'a> {
    /// The scale the compositor draws this screen at (Mutter says so for virtual monitors).
    /// Pointer and touch positions are in pixels divided by it.
    Scale(f32),
    /// The cursor moved or changed (only when cursor metadata was asked for). It can come with
    /// or without a new picture.
    Cursor(Cursor),
    /// The stream (re)negotiated: earlier buffers are gone.
    Format { width: u32, height: u32, modifier: u64 },
    Frame(&'a RawFrame),
}

struct State {
    cursor: bool,
    /// For explicit sync; `None` if this computer has no DRM device to wait on (then it isn't offered).
    sync: Option<syncobj::Syncobjs>,
    format: spa::param::video::VideoInfoRaw,
    on_event: Box<dyn FnMut(Event)>,
}

/// Run the stream on this thread until `quit` fires. `scale` is the HiDPI scale wanted for a
/// virtual monitor (Mutter reads it from a stream tag); `None` leaves it to the compositor.
/// With `cursor`, the cursor comes as [`Event::Cursor`] (the stream must have been made with
/// the cursor as metadata).
pub fn run(node: u32, want: (u32, u32), fps: u32, scale: Option<f32>, cursor: bool, modifiers: &[u64], on_event: Box<dyn FnMut(Event)>, quit: pw::channel::Receiver<()>) -> Result<()> {
    use spa::param::video::VideoFormat as V;
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connect to PipeWire")?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "remoteman",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let ml_err = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(State { cursor, sync: syncobj::Syncobjs::open().inspect_err(|e| eprintln!("explicit sync: {e:#}")).ok(), format: Default::default(), on_event })
        .state_changed(move |_, _, old, new| {
            if matches!(new, pw::stream::StreamState::Error(_))
                || (old == pw::stream::StreamState::Streaming && new == pw::stream::StreamState::Unconnected)
            {
                ml_err.quit();
            }
        })
        .param_changed(|stream, st, id, param| {
            let Some(param) = param else { return };
            if id == spa::sys::SPA_PARAM_Tag {
                for (key, value) in read_tags(param) {
                    if key == "org.gnome.scale" {
                        if let Ok(scale) = value.parse::<f32>() {
                            (st.on_event)(Event::Scale(scale));
                        }
                    }
                }
                return;
            }
            if id != spa::param::ParamType::Format.as_raw() || st.format.parse(param).is_err() {
                return;
            }
            let s = st.format.size();
            if let Some(sync) = &st.sync {
                sync.clear();
            }
            (st.on_event)(Event::Format { width: s.width, height: s.height, modifier: st.format.modifier() });
            let mut params = Vec::new();
            // Explicit sync first (Mutter on NVIDIA shares DMA-BUFs only so), then without it
            // (KWin), whichever the compositor takes.
            if let (Some(_), Ok(b)) = (&st.sync, buffers_param_synced()) {
                params.push(b);
            }
            if let Ok(b) = buffers_param(true) {
                params.push(b);
            }
            if let (Some(_), Ok(m)) = (&st.sync, sync_meta_param()) {
                params.push(m);
            }
            if st.cursor {
                if let Ok(m) = cursor_meta_param() {
                    params.push(m);
                }
            }
            update_params(stream, &params);
        })
        .remove_buffer(|_, st, raw_pw| {
            let Some(sync) = &st.sync else { return };
            if raw_pw.is_null() {
                return;
            }
            // SAFETY: `raw_pw` is a live `pw_buffer` being removed by PipeWire; its `spa_buffer`
            // and `datas` slice remain valid for the duration of `remove_buffer`, before PipeWire
            // closes the underlying fds.
            unsafe {
                let spa_buf = (*raw_pw).buffer;
                if spa_buf.is_null() || (*spa_buf).datas.is_null() || (*spa_buf).n_datas == 0 {
                    return;
                }
                let datas = std::slice::from_raw_parts(
                    (*spa_buf).datas as *const spa::buffer::Data,
                    (*spa_buf).n_datas as usize,
                );
                for d in datas {
                    if d.type_().as_raw() == SPA_DATA_SYNCOBJ {
                        sync.evict(d.fd());
                    }
                }
            }
        })
        .process(|stream, st| {
            struct QueueGuard<'a>(&'a pw::stream::Stream, *mut pw::sys::pw_buffer);
            impl Drop for QueueGuard<'_> {
                fn drop(&mut self) {
                    // SAFETY: `self.1` was dequeued from `self.0` and is queued back exactly once.
                    unsafe { self.0.queue_raw_buffer(self.1) };
                }
            }
            // SAFETY: PipeWire owns the dequeued buffer until `QueueGuard::drop` returns it.
            let raw_pw = unsafe { stream.dequeue_raw_buffer() };
            if raw_pw.is_null() {
                return;
            }
            let _guard = QueueGuard(stream, raw_pw);
            // SAFETY: `raw_pw` is non-null for the duration of `_guard`.
            let spa_buf: *mut spa::sys::spa_buffer = unsafe { (*raw_pw).buffer };
            if spa_buf.is_null() {
                return;
            }
            if st.cursor {
                // SAFETY: `spa_buf` points to the dequeued `spa_buffer` for the duration of
                // this callback; `spa_buffer_find_meta` returns the exact metadata pointer & size.
                unsafe {
                    let meta = spa::sys::spa_buffer_find_meta(spa_buf, spa::sys::SPA_META_Cursor);
                    if !meta.is_null() && !(*meta).data.is_null() {
                        let cursor = read_cursor((*meta).data.cast::<u8>(), (*meta).size as usize);
                        (st.on_event)(Event::Cursor(cursor));
                    }
                }
            }
            let size = st.format.size();
            let modifier = st.format.modifier();
            // With explicit sync: the picture's syncobjs are the second and third data.
            let sync = unsafe {
                let ptr = spa::sys::spa_buffer_find_meta_data(
                    spa_buf,
                    SPA_META_SYNC_TIMELINE,
                    std::mem::size_of::<SpaMetaSyncTimeline>(),
                ) as *mut SpaMetaSyncTimeline;
                (!ptr.is_null()).then_some(ptr)
            };
            // SAFETY: `spa_buf` is uniquely borrowed in this callback; `spa::buffer::Data` is
            // `#[repr(transparent)]` over `spa_sys::spa_data` (same as `Buffer::datas_mut`).
            let datas: &mut [spa::buffer::Data] = unsafe {
                if (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
                    std::slice::from_raw_parts_mut(
                        (*spa_buf).datas as *mut spa::buffer::Data,
                        (*spa_buf).n_datas as usize,
                    )
                } else {
                    &mut []
                }
            };
            let points = match (sync, &st.sync) {
                (Some(m), Some(_)) if datas.len() >= 3 && datas[1].type_().as_raw() == SPA_DATA_SYNCOBJ && datas[2].type_().as_raw() == SPA_DATA_SYNCOBJ => {
                    // SAFETY: the meta is this buffer's, shared with the compositor for exactly
                    // this: we say we will signal the release point ourselves.
                    let m = unsafe { &mut *m };
                    m.flags &= !SPA_META_SYNC_TIMELINE_UNSCHEDULED_RELEASE;
                    Some((datas[1].fd(), m.acquire_point, datas[2].fd(), m.release_point))
                }
                _ => None,
            };
            // Whatever happens to the picture, the buffer goes back to the compositor.
            struct Release<'a>(Option<(&'a syncobj::Syncobjs, i32, u64)>);
            impl Drop for Release<'_> {
                fn drop(&mut self) {
                    if let Some((s, fd, point)) = self.0
                        && let Err(e) = s.signal(fd, point)
                    {
                        eprintln!("{e:#}");
                    }
                }
            }
            let _release = Release(points.zip(st.sync.as_ref()).map(|((_, _, fd, point), s)| (s, fd, point)));
            let Some(d) = datas.first_mut() else { return };
            if d.type_() != spa::buffer::DataType::DmaBuf {
                return;
            }
            let chunk = d.chunk();
            // A buffer with no new picture (the cursor moved, nothing else) has no acquire point
            // that will ever be reached: waiting for it only held the stream up.
            if chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED) || chunk.size() == 0 {
                return;
            }
            if let (Some((fd, point, _, _)), Some(s)) = (points, &st.sync)
                && let Err(e) = s.wait(fd, point, std::time::Duration::from_millis(100))
            {
                eprintln!("{e:#}");
                return;
            }
            let stride = match chunk.stride() {
                s if s > 0 => s as u32,
                _ => size.width * 4,
            };
            let frame = RawFrame { fd: d.fd() as i32, modifier, offset: chunk.offset(), stride, width: size.width, height: size.height };
            (st.on_event)(Event::Frame(&frame));
        })
        .register()?;

    let value = format_param(&[V::BGRx, V::BGRA], Some(modifiers), want, fps)?;
    let tag = match scale {
        Some(s) => Some(tag_param(&[("org.gnome.preferred-scale", &format!("{s}"))])?),
        None => None,
    };
    let mut params = vec![spa::pod::Pod::from_bytes(&value).context("format pod")?];
    if let Some(tag) = &tag {
        params.push(spa::pod::Pod::from_bytes(tag).context("tag pod")?);
    }
    // No MAP_BUFFERS: the pixels never come to the CPU.
    stream.connect(spa::utils::Direction::Input, Some(node), pw::stream::StreamFlags::AUTOCONNECT, &mut params)?;
    let ml = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| ml.quit());
    mainloop.run();
    Ok(())
}

fn serialize(obj: spa::pod::Object) -> Result<Vec<u8>> {
    Ok(spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map_err(|e| anyhow::anyhow!("serialize pod: {e:?}"))?
        .0
        .into_inner())
}

/// One EnumFormat for `formats`; with `modifiers`, for DMA-BUFs in those layouts.
fn format_param(formats: &[spa::param::video::VideoFormat], modifiers: Option<&[u64]>, want: (u32, u32), fps: u32) -> Result<Vec<u8>> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::pod::{ChoiceValue, Property, PropertyFlags, Value};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

    let prop = |key: FormatProperties, value| Property { key: key.as_raw(), flags: PropertyFlags::empty(), value };
    let mut properties = vec![
        prop(FormatProperties::MediaType, Value::Id(Id(MediaType::Video.as_raw()))),
        prop(FormatProperties::MediaSubtype, Value::Id(Id(MediaSubtype::Raw.as_raw()))),
        prop(
            FormatProperties::VideoFormat,
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: Id(formats[0].as_raw()),
                    alternatives: formats.iter().map(|f| Id(f.as_raw())).collect(),
                },
            ))),
        ),
        prop(
            FormatProperties::VideoSize,
            Value::Choice(ChoiceValue::Rectangle(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Rectangle { width: want.0, height: want.1 },
                    min: Rectangle { width: 1, height: 1 },
                    max: Rectangle { width: 8192, height: 8192 },
                },
            ))),
        ),
        prop(FormatProperties::VideoFramerate, Value::Fraction(Fraction { num: 0, denom: 1 })),
        prop(
            FormatProperties::VideoMaxFramerate,
            Value::Choice(ChoiceValue::Fraction(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Fraction { num: fps, denom: 1 },
                    min: Fraction { num: 1, denom: 1 },
                    max: Fraction { num: fps, denom: 1 },
                },
            ))),
        ),
    ];
    if let Some(mods) = modifiers {
        // Mandatory: only producers that can allocate one of these layouts match this format.
        properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default: mods[0] as i64, alternatives: mods.iter().map(|&m| m as i64).collect() },
            ))),
        });
    }
    serialize(spa::pod::Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties,
    })
}

/// The Buffers param for explicit sync: DMA-BUFs, each with two syncobjs and the timeline meta.
fn buffers_param_synced() -> Result<Vec<u8>> {
    use spa::pod::{Property, PropertyFlags, Value};
    serialize(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            Property { key: spa::sys::SPA_PARAM_BUFFERS_dataType, flags: PropertyFlags::empty(), value: Value::Int((1 << spa::sys::SPA_DATA_DmaBuf) | (1 << SPA_DATA_SYNCOBJ)) },
            Property { key: SPA_PARAM_BUFFERS_META_TYPE, flags: PropertyFlags::MANDATORY, value: Value::Int(1 << SPA_META_SYNC_TIMELINE) },
        ],
    })
}

/// The Meta param for explicit sync's timeline points, with the release point ours to signal.
fn sync_meta_param() -> Result<Vec<u8>> {
    use spa::pod::{Property, PropertyFlags, Value};
    serialize(spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa::param::ParamType::Meta.as_raw(),
        properties: vec![
            Property { key: spa::sys::SPA_PARAM_META_type, flags: PropertyFlags::empty(), value: Value::Id(spa::utils::Id(SPA_META_SYNC_TIMELINE)) },
            Property { key: spa::sys::SPA_PARAM_META_size, flags: PropertyFlags::empty(), value: Value::Int(std::mem::size_of::<SpaMetaSyncTimeline>() as i32) },
            // Dropped if the compositor doesn't have it.
            Property { key: SPA_PARAM_META_FEATURES, flags: PropertyFlags::from_bits_retain(SPA_POD_PROP_FLAG_DROP), value: Value::Int(SPA_META_FEATURE_SYNC_TIMELINE_RELEASE as i32) },
        ],
    })
}

/// The Buffers param: which kind of memory we accept for the negotiated format.
fn buffers_param(dmabuf: bool) -> Result<Vec<u8>> {
    use spa::pod::{Property, PropertyFlags, Value};
    let kinds = if dmabuf {
        1 << spa::sys::SPA_DATA_DmaBuf
    } else {
        (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)
    };
    serialize(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![Property {
            key: spa::sys::SPA_PARAM_BUFFERS_dataType,
            flags: PropertyFlags::empty(),
            value: Value::Int(kinds as i32),
        }],
    })
}

fn update_params(stream: &pw::stream::Stream, params: &[Vec<u8>]) {
    let pods: Option<Vec<&spa::pod::Pod>> = params.iter().map(|p| spa::pod::Pod::from_bytes(p)).collect();
    if let Some(mut pods) = pods {
        if let Err(e) = stream.update_params(&mut pods) {
            eprintln!("update stream params: {e}");
        }
    }
}

/// A Tag param: key and value pairs from this (the consuming) side of the stream.
fn tag_param(items: &[(&str, &str)]) -> Result<Vec<u8>> {
    use spa::pod::{Property, PropertyFlags, Value};
    let mut info = vec![Value::Int(items.len() as i32)];
    for (k, v) in items {
        info.push(Value::String((*k).to_owned()));
        info.push(Value::String((*v).to_owned()));
    }
    serialize(spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_ParamTag,
        id: spa::sys::SPA_PARAM_Tag,
        properties: vec![
            Property { key: spa::sys::SPA_PARAM_TAG_direction, flags: PropertyFlags::empty(), value: Value::Id(spa::utils::Id(spa::sys::SPA_DIRECTION_INPUT)) },
            Property { key: spa::sys::SPA_PARAM_TAG_info, flags: PropertyFlags::empty(), value: Value::Struct(info) },
        ],
    })
}
