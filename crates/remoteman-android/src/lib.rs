//! remoteman for Android: the shared core and the video decoder, for the Kotlin app in
//! `android/` (class `com.ruxn.remoteman.Core`). On other systems this crate is empty
//! (except its pure-Rust `wan` module under `cfg(test)`).
//!
//! The picture never goes through Java: frames come from the core's thread straight into a
//! MediaCodec decoder that draws into the app's Surface. Kotlin is told only about the
//! connection (stages, pairing, the stream's format, the end) and sends input in.

#[cfg(any(target_os = "android", test))]
mod handles {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    /// Synchronized, raw-pointer-free handle table mapping positive `i64` IDs (`jlong`) to
    /// reference-counted session handles so concurrent JNI calls can never use-after-free while
    /// another thread closes the handle.
    pub(crate) struct HandleRegistry<T> {
        entries: OnceLock<Mutex<HashMap<i64, Arc<T>>>>,
        next_id: AtomicI64,
    }

    impl<T> HandleRegistry<T> {
        pub(crate) const fn new() -> Self {
            Self { entries: OnceLock::new(), next_id: AtomicI64::new(1) }
        }

        fn map(&self) -> &Mutex<HashMap<i64, Arc<T>>> {
            self.entries.get_or_init(|| Mutex::new(HashMap::new()))
        }

        pub(crate) fn insert(&self, value: T) -> i64 {
            let value = Arc::new(value);
            let mut map = self.map().lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                if id <= 0 {
                    let _ = self.next_id.compare_exchange(
                        id.wrapping_add(1),
                        1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                    continue;
                }
                if !map.contains_key(&id) {
                    map.insert(id, value);
                    return id;
                }
            }
        }

        pub(crate) fn get(&self, id: i64) -> Option<Arc<T>> {
            if id <= 0 {
                return None;
            }
            let map = self.map().lock().unwrap_or_else(|e| e.into_inner());
            map.get(&id).cloned()
        }

        pub(crate) fn remove(&self, id: i64) -> Option<Arc<T>> {
            if id <= 0 {
                return None;
            }
            let mut map = self.map().lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&id)
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::thread;

        use super::HandleRegistry;

        struct Tracked {
            id: usize,
            dropped: Arc<AtomicUsize>,
        }

        impl Drop for Tracked {
            fn drop(&mut self) {
                self.dropped.fetch_add(1, Ordering::SeqCst);
            }
        }

        #[test]
        fn insert_get_remove_and_rejects_invalid_ids() {
            let reg = HandleRegistry::<usize>::new();
            assert!(reg.get(0).is_none());
            assert!(reg.get(-1).is_none());
            assert!(reg.get(99).is_none());
            assert!(reg.remove(0).is_none());
            assert!(reg.remove(-42).is_none());

            let h1 = reg.insert(10);
            let h2 = reg.insert(20);
            assert!(h1 > 0);
            assert!(h2 > h1);
            assert_eq!(reg.get(h1).as_deref(), Some(&10));
            assert_eq!(reg.get(h2).as_deref(), Some(&20));

            let removed = reg.remove(h1).expect("handle must be present once");
            assert_eq!(*removed, 10);
            assert!(reg.get(h1).is_none());
            assert!(reg.remove(h1).is_none());
            assert_eq!(reg.get(h2).as_deref(), Some(&20));
            assert!(reg.remove(h2).is_some());
        }

        #[test]
        fn concurrent_get_and_remove_never_uaf_and_drops_once_after_last_reader() {
            let reg = Arc::new(HandleRegistry::<Tracked>::new());
            let dropped = Arc::new(AtomicUsize::new(0));
            let active_id = Arc::new(std::sync::atomic::AtomicI64::new(0));
            let done = Arc::new(AtomicBool::new(false));
            let readers = 6;
            let barrier = Arc::new(Barrier::new(readers + 1));

            let mut joins = Vec::with_capacity(readers);
            for _ in 0..readers {
                let reg = Arc::clone(&reg);
                let active_id = Arc::clone(&active_id);
                let done = Arc::clone(&done);
                let barrier = Arc::clone(&barrier);
                joins.push(thread::spawn(move || {
                    barrier.wait();
                    let mut hits = 0usize;
                    while !done.load(Ordering::Acquire) {
                        let id = active_id.load(Ordering::Acquire);
                        if let Some(h) = reg.get(id) {
                            // Touch the payload while another thread may concurrently remove `id`.
                            assert!(h.id < 500);
                            hits += 1;
                            thread::yield_now();
                        }
                    }
                    hits
                }));
            }

            barrier.wait();
            let sessions = 250usize;
            for i in 0..sessions {
                let id = reg.insert(Tracked { id: i, dropped: Arc::clone(&dropped) });
                active_id.store(id, Ordering::Release);
                thread::yield_now();
                let removed = reg.remove(id).expect("inserted handle must exist");
                assert_eq!(removed.id, i);
                drop(removed);
                assert!(reg.remove(id).is_none());
            }
            done.store(true, Ordering::Release);

            for j in joins {
                let _ = j.join().expect("reader thread must not panic");
            }
            assert_eq!(dropped.load(Ordering::SeqCst), sessions);
        }
    }
}

#[cfg(any(target_os = "android", test))]
mod relay;
#[cfg(any(target_os = "android", test))]
mod wan;

#[cfg(target_os = "android")]
mod bench;
#[cfg(target_os = "android")]
mod decoder;
#[cfg(target_os = "android")]
mod sound;

#[cfg(target_os = "android")]
mod jni_bridge {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use jni::objects::{GlobalRef, JClass, JObject, JString, JValueOwned};
    use jni::sys::{jboolean, jfloat, jint, jintArray, jlong, jlongArray, jstring};
    use jni::{JNIEnv, JavaVM};
    use remoteman_core::{
        Button, Chroma, Client, Codec, Display, Event, Frame, Handler, Message, Options, Packet,
        Stage, StreamInfo, TouchPhase,
    };

    use crate::bench;
    use crate::decoder::{self, Decoder};
    use crate::sound;
    use crate::wan::{
        self, GamingSessionState, PointerPipeline, parse_modes, parse_placement,
        sound_flags_to_args,
    };

    /// The app's `Core.Listener`, called on the core's threads.
    struct Listener {
        vm: JavaVM,
        obj: GlobalRef,
    }

    impl Listener {
        fn call(
            &self,
            name: &str,
            sig: &str,
            args: impl for<'a> FnOnce(&mut JNIEnv<'a>) -> jni::errors::Result<Vec<JValueOwned<'a>>>,
        ) {
            let Ok(mut env) = self.vm.attach_current_thread_as_daemon() else { return };
            let obj = self.obj.as_obj();
            let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
                let owned = args(env)?;
                let args: Vec<_> = owned.iter().map(|v| v.borrow()).collect();
                env.call_method(obj, name, sig, &args)?;
                Ok(())
            });
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
            }
        }

        fn string(&self, name: &str, text: &str) {
            self.call(name, "(Ljava/lang/String;)V", |env| {
                Ok(vec![JValueOwned::Object(env.new_string(text)?.into())])
            });
        }
    }

    struct Session {
        listener: Arc<Listener>,
        decoder: Decoder,
        /// Set when the decoder dropped a frame: the next call from the app asks for a keyframe
        /// (the handler can't reach the client itself).
        want_keyframe: Arc<AtomicBool>,
        sound: Arc<SoundSlot>,
        audio_origin: Instant,
        bitrate_bps: Arc<AtomicU32>,
        host_us: Arc<AtomicU32>,
        stream_hdr: Arc<AtomicBool>,
    }

    /// The sound, shared by the core's thread (packets, the format) and the app's calls (on, off).
    #[derive(Default)]
    struct SoundSlot {
        player: Mutex<Option<sound::Player>>,
        /// What the host said its packets carry; stereo until it says.
        mono: AtomicBool,
        /// Another app has the sound for now.
        muted: AtomicBool,
    }

    impl SoundSlot {
        fn channels(&self) -> remoteman_audio::Channels {
            if self.mono.load(Ordering::Relaxed) {
                remoteman_audio::Channels::Mono
            } else {
                remoteman_audio::Channels::Stereo
            }
        }

        /// Start playing (a player for the current format), or stop.
        fn set(&self, on: bool) {
            let mut player = self.player.lock().unwrap();
            if !on {
                *player = None;
                return;
            }
            if player.as_ref().is_some_and(|p| p.channels == self.channels()) {
                return;
            }
            *player = None;
            match sound::Player::open(self.channels()) {
                Ok(p) => {
                    p.mute(self.muted.load(Ordering::Relaxed));
                    *player = Some(p);
                }
                Err(e) => log::warn!("sound: {e:#}"),
            }
        }
    }

    impl Handler for Session {
        fn stream(&mut self, info: &StreamInfo) {
            log::info!(
                "stream {}: {:?} {}x{} at {} Hz, {}",
                info.epoch,
                info.mode,
                info.width,
                info.height,
                info.refresh,
                info.colour
            );
            self.stream_hdr.store(info.colour.eq_ignore_ascii_case("bt2020-pq"), Ordering::Relaxed);
            self.decoder.stream(info);
            let codec = match info.mode.codec {
                Codec::Hevc => "HEVC",
                Codec::Av1 => "AV1",
            };
            let chroma = if info.mode.chroma == Chroma::C444 { "4:4:4" } else { "4:2:0" };
            let text = format!(
                "{codec} {chroma} {}-bit, {}×{} at {} Hz",
                info.mode.depth, info.width, info.height, info.refresh
            );
            let (w, h) = (info.width as i32, info.height as i32);
            self.listener.call("onStream", "(Ljava/lang/String;II)V", |env| {
                Ok(vec![
                    JValueOwned::Object(env.new_string(text)?.into()),
                    JValueOwned::Int(w),
                    JValueOwned::Int(h),
                ])
            });
        }

        fn frame(&mut self, frame: &Frame, age_us: Option<i64>) {
            if !self.decoder.frame(frame, age_us) {
                self.want_keyframe.store(true, Ordering::Relaxed);
            }
        }

        fn message(&mut self, message: &Message) {
            match message {
                Message::SoundFormat { codec, rate, channels, frame_us } => {
                    log::info!(
                        "sound format: {codec} {rate} Hz, {channels} channels, {frame_us} µs a packet"
                    );
                    if codec != "opus"
                        || *rate != remoteman_audio::SAMPLE_RATE
                        || *frame_us as u64 != remoteman_audio::FRAME_US
                    {
                        log::warn!("sound: this format can't be played here");
                    }
                    self.sound.mono.store(*channels == 1, Ordering::Relaxed);
                    // A player for another channel count is made anew.
                    let playing = self.sound.player.lock().unwrap().is_some();
                    if playing {
                        self.sound.set(true);
                    }
                }
                Message::Status { bitrate, host_us } => {
                    if let Some(b) = bitrate {
                        self.bitrate_bps.store(*b, Ordering::Relaxed);
                    }
                    if let Some(h) = host_us {
                        self.host_us.store(*h, Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }

        fn rumble(&mut self, pad: u8, large: u8, small: u8) {
            self.listener.call("onRumble", "(III)V", |_| {
                Ok(vec![
                    JValueOwned::Int(pad as i32),
                    JValueOwned::Int(large as i32),
                    JValueOwned::Int(small as i32),
                ])
            });
        }

        fn supports_sound_red(&self) -> bool {
            true
        }

        fn sound_with_flags(&mut self, packet: &Packet, flags: u8) {
            let arrival_us = self.audio_origin.elapsed().as_micros() as u64;
            let (start, is_red) = sound_flags_to_args(packet.start, flags);
            if let Some(player) = self.sound.player.lock().unwrap().as_ref() {
                player.push_packet(packet.seq, start, &packet.data, is_red, arrival_us);
            }
        }

        fn sound(&mut self, packet: &Packet) {
            let arrival_us = self.audio_origin.elapsed().as_micros() as u64;
            if let Some(player) = self.sound.player.lock().unwrap().as_ref() {
                player.push_packet(packet.seq, packet.start, &packet.data, false, arrival_us);
            }
        }

        fn stage(&mut self, stage: Stage) {
            let n = stage as i32;
            self.listener.call("onStage", "(I)V", |_| Ok(vec![JValueOwned::Int(n)]));
        }

        fn pairing(&mut self, code: &str, seconds: u32) {
            let s = seconds as i32;
            self.listener.call("onPairing", "(Ljava/lang/String;I)V", |env| {
                Ok(vec![
                    JValueOwned::Object(env.new_string(code)?.into()),
                    JValueOwned::Int(s),
                ])
            });
        }

        fn closed(&mut self, reason: &str) {
            log::info!("closed: {reason}");
            self.decoder.stop();
            self.sound.set(false);
            self.listener.string("onClosed", reason);
        }
    }

    struct Handle {
        decoder: Arc<decoder::Stats>,
        want_keyframe: Arc<AtomicBool>,
        sound: Arc<SoundSlot>,
        bitrate_bps: Arc<AtomicU32>,
        host_us: Arc<AtomicU32>,
        stream_hdr: Arc<AtomicBool>,
        // Declared before `client` so dropping `Handle` stops and releases the pointer pipeline
        // before dropping the last `Arc<Client>`.
        pointer: PointerPipeline<Client>,
        gaming: Mutex<GamingSessionState>,
        client: Arc<Client>,
    }

    impl Handle {
        fn keyframe_if_wanted(&self) {
            if self.want_keyframe.swap(false, Ordering::Relaxed) {
                log::info!("asking for a keyframe");
                self.client.send_message(Message::Keyframe);
            }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            self.pointer.stop();
            self.sound.set(false);
        }
    }

    static HANDLES: crate::handles::HandleRegistry<Handle> =
        crate::handles::HandleRegistry::new();

    fn insert_handle(handle: Handle) -> jlong {
        HANDLES.insert(handle)
    }

    fn get_handle(h: jlong) -> Option<Arc<Handle>> {
        HANDLES.get(h)
    }

    fn remove_handle(h: jlong) -> Option<Arc<Handle>> {
        HANDLES.remove(h)
    }

    fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
            log::error!("a panic was caught at the Java boundary");
            default
        })
    }

    /// "name" or "name:port", as the app keeps it, to what the core is given (and names its key by).
    fn with_port(host: &str) -> String {
        let host = host.trim();
        if host.contains(':') {
            host.to_owned()
        } else {
            format!("{host}:{}", remoteman_core::PORT)
        }
    }

    fn text(env: &mut JNIEnv, s: &JString) -> String {
        env.get_string(s).map(Into::into).unwrap_or_default()
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn JNI_OnLoad(_vm: JavaVM, _: *mut std::ffi::c_void) -> jint {
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("remoteman")
                .with_max_level(log::LevelFilter::Debug),
        );
        jni::sys::JNI_VERSION_1_6
    }

    /// `Core.connect(host, stateDir, name, pair, width, height, scale, refresh, decoders,
    /// placement, surface, listener)`: placement 0 an extra display, 1 the main one, 2 the only
    /// one, 3 a mirror; blocks until the host answers, so call it off the main thread. Returns a
    /// handle, or 0 after `listener.onClosed(reason)`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_connect<'l>(
        mut env: JNIEnv<'l>, _class: JClass<'l>, host: JString<'l>, state: JString<'l>, name: JString<'l>,
        pair: jboolean, width: jint, height: jint, scale: jfloat, refresh: jint,
        decoders: JString<'l>, placement: jint, surface: JObject<'l>, listener: JObject<'l>,
    ) -> jlong {
        connect_inner(&mut env, host, state, name, pair, width, height, scale, refresh, decoders, placement, surface, listener, None, None, None, None, None)
    }

    #[unsafe(no_mangle)]
    #[allow(clippy::too_many_arguments)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_connectWithRelay<'l>(
        mut env: JNIEnv<'l>, _class: JClass<'l>, host: JString<'l>, state: JString<'l>, name: JString<'l>,
        pair: jboolean, width: jint, height: jint, scale: jfloat, refresh: jint,
        decoders: JString<'l>, placement: jint, surface: JObject<'l>, listener: JObject<'l>,
        relay_addr: JString<'l>, relay_tls: JString<'l>, relay_tls_fp: JString<'l>,
        relay_token: JString<'l>, expect_fp: JString<'l>,
    ) -> jlong {
        let (ra, rt, rfp, rtok, efp) = (
            crate::relay::opt_text(&mut env, &relay_addr), crate::relay::opt_text(&mut env, &relay_tls),
            crate::relay::opt_text(&mut env, &relay_tls_fp), crate::relay::opt_text(&mut env, &relay_token),
            crate::relay::opt_text(&mut env, &expect_fp),
        );
        connect_inner(&mut env, host, state, name, pair, width, height, scale, refresh, decoders, placement, surface, listener, ra, rt, rfp, rtok, efp)
    }

    #[allow(clippy::too_many_arguments)]
    fn connect_inner<'l>(
        env: &mut JNIEnv<'l>, host: JString<'l>, state: JString<'l>, name: JString<'l>,
        pair: jboolean, width: jint, height: jint, scale: jfloat, refresh: jint,
        decoders: JString<'l>, placement: jint, surface: JObject<'l>, listener: JObject<'l>,
        relay_addr: Option<String>, relay_tls: Option<String>, relay_tls_fp: Option<String>,
        relay_token: Option<String>, expect_fp: Option<String>,
    ) -> jlong {
        guard(0, move || {
            let (host, state, name, decoders) = (text(env, &host), text(env, &state), text(env, &name), text(env, &decoders));
            let Ok(vm) = env.get_java_vm() else { return 0 };
            let Ok(obj) = env.new_global_ref(&listener) else { return 0 };
            let listener = Arc::new(Listener { vm, obj });
            // SAFETY: `env` and `surface` are valid JNI handles for the duration of this call.
            let Some(window) = (unsafe { ndk::native_window::NativeWindow::from_surface(env.get_raw(), surface.as_raw()) }) else {
                listener.string("onClosed", "the picture's surface isn't there");
                return 0;
            };
            let modes = parse_modes(&decoders);
            let display = Display { width: width as u32, height: height as u32, scale, refresh: refresh as u32, placement: parse_placement(placement), hdr: false, headroom: 0.0 };
            let host = if host.starts_with("relay:") { host } else { with_port(&host) };
            let (decoder, want_keyframe, bitrate_bps, host_us, stream_hdr) = (Decoder::new(window), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
            let stats = decoder.stats();
            let options = Options {
                host, state: PathBuf::from(state), name, pair: pair != 0, display, decoders: modes.clone(),
                input_mode: Default::default(), test_drop_one_in: None, test_delay_lost_ms: None,
                cursor: false, unlock: None, attach_only: false,
                wan_relay: crate::relay::resolve_relay(relay_addr, relay_tls, relay_tls_fp, relay_token),
                expect_fingerprint: crate::relay::clean_expect_fp(expect_fp),
            };
            let sound = Arc::new(SoundSlot::default());
            let session = Session {
                listener: listener.clone(),
                decoder,
                want_keyframe: want_keyframe.clone(),
                sound: sound.clone(),
                audio_origin: Instant::now(),
                bitrate_bps: bitrate_bps.clone(),
                host_us: host_us.clone(),
                stream_hdr: stream_hdr.clone(),
            };
            match Client::connect(options, session) {
                Ok(client) => {
                    // The host may want a code from an authenticator app before the picture starts.
                    let asked = listener.clone();
                    client.on_second_factor(move |left| {
                        let left = left.map_or(-1, |n| n as i32);
                        asked.call("onSecondFactor", "(I)V", |_| {
                            Ok(vec![JValueOwned::Int(left)])
                        });
                    });
                    let client = Arc::new(client);
                    let pointer = PointerPipeline::new(Arc::clone(&client));
                    let gaming = Mutex::new(GamingSessionState::new(display, modes));
                    insert_handle(Handle {
                        decoder: stats,
                        want_keyframe,
                        sound,
                        bitrate_bps,
                        host_us,
                        stream_hdr,
                        pointer,
                        gaming,
                        client,
                    })
                }
                Err(e) => {
                    log::warn!("connect: {e:#}");
                    listener.string("onClosed", &format!("{e:#}"));
                    0
                }
            }
        })
    }

    /// `Core.close(handle)`: leave and free the session.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_close(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
    ) {
        guard((), || {
            if let Some(handle) = remove_handle(h) {
                handle.pointer.stop();
                handle.sound.set(false);
                // Dropping `handle` outside the registry lock shuts down `Client` once any
                // concurrent JNI call holding its own `Arc<Handle>` completes.
                drop(handle);
            }
        })
    }

    /// `Core.stats(handle)`: [frames lost, keyframes asked for, round trip µs, frames decoded,
    /// frames dropped before the decoder, newest frame's age when shown in µs (-1 not known),
    /// current host bitrate in bits/s (0 if unknown), host encode/capture latency in µs (0 if unknown)].
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_stats<'l>(
        env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
    ) -> jintArray {
        guard(std::ptr::null_mut(), || {
            let Some(handle) = get_handle(h) else { return std::ptr::null_mut() };
            handle.keyframe_if_wanted();
            let s = handle.client.stats();
            let d = &handle.decoder;
            let values = [
                s.lost as i32,
                s.keyframe_requests as i32,
                s.round_trip_us as i32,
                d.decoded.load(Ordering::Relaxed) as i32,
                d.dropped.load(Ordering::Relaxed) as i32,
                d.age_us.load(Ordering::Relaxed),
                handle.bitrate_bps.load(Ordering::Relaxed).min(i32::MAX as u32) as i32,
                handle.host_us.load(Ordering::Relaxed).min(i32::MAX as u32) as i32,
            ];
            let Ok(array) = env.new_int_array(values.len() as i32) else {
                return std::ptr::null_mut();
            };
            let _ = env.set_int_array_region(&array, 0, &values);
            array.into_raw()
        })
    }

    /// `Core.wanStats(handle)`: null when not connected, else
    /// `[repaired, nack_repaired, reorder_saved, max_datagram_size, rtt_p95_us, rtt_jitter_us,
    /// freeze_ms_total, estimated_bps]`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_connectionPath(_env: JNIEnv, _class: JClass, h: jlong) -> jint {
        guard(0, || get_handle(h).map_or(0, |h| h.client.connection_path() as u8 as jint))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_wanStats<'l>(
        env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
    ) -> jlongArray {
        guard(std::ptr::null_mut(), || {
            let Some(handle) = get_handle(h) else { return std::ptr::null_mut() };
            let values = wan::client_wan_stats_array(&handle.client);
            let Ok(array) = env.new_long_array(values.len() as i32) else {
                return std::ptr::null_mut();
            };
            let _ = env.set_long_array_region(&array, 0, &values);
            array.into_raw()
        })
    }

    /// `Core.host(handle)`: "name\tos\tfingerprint".
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_host<'l>(
        env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
    ) -> jstring {
        guard(std::ptr::null_mut(), || {
            let Some(handle) = get_handle(h) else { return std::ptr::null_mut() };
            let c = &handle.client;
            env.new_string(format!("{}\t{}\t{}", c.host_name, c.host_os, c.host_fingerprint))
                .map(|s| s.into_raw())
                .unwrap_or(std::ptr::null_mut())
        })
    }

    /// `Core.touch(handle, phase, slot, x, y)`: phase 0 down, 1 move, 2 up; x and y are fractions
    /// of the display.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_touch(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        phase: jint,
        slot: jint,
        x: jfloat,
        y: jfloat,
    ) {
        guard((), || {
            let Some(handle) = get_handle(h) else { return };
            handle.keyframe_if_wanted();
            handle.pointer.flush_now();
            let phase = match phase {
                0 => TouchPhase::Down,
                1 => TouchPhase::Move,
                _ => TouchPhase::Up,
            };
            handle.client.send(Event::Touch { phase, slot: slot as u8, x, y });
        })
    }

    /// `Core.pointerTo(handle, x, y)`: the mouse pointer, as fractions of the display; coalesced
    /// adaptively on WAN via `WanPointerCoalescer` and immediate (0 µs) on LAN.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_pointerTo(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        x: jfloat,
        y: jfloat,
    ) {
        guard((), || {
            if let Some(handle) = get_handle(h) {
                let rtt_us = wan::effective_rtt_us(&handle.client);
                handle.pointer.push_absolute(x, y, rtt_us);
            }
        })
    }

    /// `Core.pointerBy(handle, dx, dy)`: relative pointer movement in display pixels (captured
    /// mouse; coalesced via `WanPointerCoalescer` and sent via `client.pointer_by_fps`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_pointerBy(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        dx: jfloat,
        dy: jfloat,
    ) {
        guard((), || {
            if let Some(handle) = get_handle(h) {
                let rtt_us = wan::effective_rtt_us(&handle.client);
                handle.pointer.push_relative(dx, dy, rtt_us);
            }
        })
    }

    /// `Core.pointerByFps(handle, dx, dy)`: captured 3D FPS relative mouse motion routed through
    /// `WanPointerCoalescer` -> `client.pointer_by_fps(dx, dy)` over cumulative QUIC datagrams.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_pointerByFps(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        dx: jfloat,
        dy: jfloat,
    ) {
        guard((), || {
            if let Some(handle) = get_handle(h) {
                let rtt_us = wan::effective_rtt_us(&handle.client);
                handle.pointer.push_relative(dx, dy, rtt_us);
            }
        })
    }

    /// `Core.button(handle, button, down)`: 0 left, 1 right, 2 middle. Flushes buffered pointer
    /// motion immediately (0 µs wait) before emitting the button edge.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_button(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        button: jint,
        down: jboolean,
    ) {
        guard((), || {
            let Some(handle) = get_handle(h) else { return };
            handle.pointer.flush_now();
            let button = match button {
                1 => Button::Right,
                2 => Button::Middle,
                _ => Button::Left,
            };
            handle.client.send(Event::Button { button, down: down != 0 });
        })
    }

    /// `Core.key(handle, usage, down)`: a USB HID usage on page 7. Flushes buffered pointer motion
    /// immediately (0 µs wait) before emitting the key edge.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_key(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        usage: jint,
        down: jboolean,
    ) {
        guard((), || {
            if let Some(handle) = get_handle(h) {
                handle.pointer.flush_now();
                handle.client.send(Event::Key { usage: usage as u16, down: down != 0 });
            }
        })
    }

    /// `Core.keyLinux(handle, code, down)`: a key by its Linux code, which is what Android gives
    /// as a hardware key's scan code. False when the key has no USB usage (the app may try
    /// otherwise). Flushes buffered pointer motion immediately before emitting the key edge.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_keyLinux(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        code: jint,
        down: jboolean,
    ) -> jboolean {
        guard(0, || {
            let Some(handle) = get_handle(h) else { return 0 };
            match remoteman_core::keys::linux_to_hid(code as u16) {
                Some(usage) => {
                    handle.pointer.flush_now();
                    handle.client.send(Event::Key { usage, down: down != 0 });
                    1
                }
                None => 0,
            }
        })
    }

    /// `Core.scroll(handle, dx, dy)`: in display pixels; positive dy moves towards the end.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_scroll(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        dx: jfloat,
        dy: jfloat,
    ) {
        guard((), || {
            if let Some(handle) = get_handle(h) {
                handle.pointer.flush_now();
                handle.client.send(Event::Scroll { dx, dy });
            }
        })
    }

    /// `Core.text(handle, text)`: typed text, from the on-screen keyboard.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_text<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
        text: JString<'l>,
    ) {
        guard((), || {
            let t = self::text(&mut env, &text);
            if let Some(handle) = get_handle(h) {
                if !t.is_empty() {
                    handle.pointer.flush_now();
                    handle.client.send(Event::Text(t));
                }
            }
        })
    }

    /// `Core.secondFactor(handle, code, remember)`: the answer to `onSecondFactor`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_secondFactor<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
        code: JString<'l>,
        remember: jboolean,
    ) {
        guard((), || {
            let code = text(&mut env, &code);
            if let Some(handle) = get_handle(h) {
                handle.client.second_factor(&code, remember != 0);
            }
        })
    }

    /// `Core.closeCode(handle)`: why the host ended the session (3: it no longer trusts this
    /// device, pair again), or -1 when it wasn't the host that ended it.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_closeCode(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
    ) -> jint {
        guard(-1, || get_handle(h).and_then(|h| h.client.close_code()).map_or(-1, |c| c as i32))
    }

    /// `Core.forgetHost(stateDir, host)`: throw this device's key for the host away (1 it was
    /// known, 0 it wasn't, -1 it couldn't be removed). Pairing is needed again after.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_forgetHost<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        state: JString<'l>,
        host: JString<'l>,
    ) -> jint {
        guard(-1, || {
            let (state, host) = (text(&mut env, &state), text(&mut env, &host));
            match remoteman_core::forget_host(std::path::Path::new(&state), &with_port(&host)) {
                Ok(known) => known as jint,
                Err(_) => -1,
            }
        })
    }

    /// `Core.knowsHost(stateDir, host)`: whether this device has paired with the host.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_knowsHost<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        state: JString<'l>,
        host: JString<'l>,
    ) -> jboolean {
        guard(0, || {
            let (state, host) = (text(&mut env, &state), text(&mut env, &host));
            remoteman_core::knows_host(std::path::Path::new(&state), &with_port(&host)) as jboolean
        })
    }

    /// `Core.renameHost(stateDir, oldHost, newHost)`: move a paired host's key (1 moved,
    /// 0 wasn't known, -1 failed).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_renameHost<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        state: JString<'l>,
        old_host: JString<'l>,
        new_host: JString<'l>,
    ) -> jint {
        guard(-1, || {
            let (state, old, new) = (text(&mut env, &state), text(&mut env, &old_host), text(&mut env, &new_host));
            match remoteman_core::rename_host(std::path::Path::new(&state), &with_port(&old), &with_port(&new)) {
                Ok(moved) => moved as jint,
                Err(_) => -1,
            }
        })
    }

    /// `Core.pinHost(stateDir, host, fingerprint)`: save a validated 64-hex host certificate
    /// fingerprint (1 saved, 0 invalid, -1 failed).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_pinHost<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        state: JString<'l>,
        host: JString<'l>,
        fingerprint: JString<'l>,
    ) -> jint {
        guard(-1, || {
            let (state, host, fp) = (text(&mut env, &state), text(&mut env, &host), text(&mut env, &fingerprint));
            if remoteman_core::parse_fingerprint(&fp).is_err() {
                return 0;
            }
            match remoteman_core::pin_host(std::path::Path::new(&state), &with_port(&host), &fp) {
                Ok(()) => 1,
                Err(_) => -1,
            }
        })
    }

    /// `Core.hostPin(stateDir, host)`: confirmed 64-hex certificate fingerprint, or null.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_hostPin<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        state: JString<'l>,
        host: JString<'l>,
    ) -> jstring {
        guard(std::ptr::null_mut(), || {
            let (state, host) = (text(&mut env, &state), text(&mut env, &host));
            match remoteman_core::host_pin(std::path::Path::new(&state), &with_port(&host)) {
                Some(fp) => env.new_string(fp).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
                None => std::ptr::null_mut(),
            }
        })
    }

    /// `Core.benchSurface(path, surface)`: play a recording (RMREC1) through the decoder into the
    /// surface at its own rate; returns the results as JSON ({"error": ...} if it couldn't). The
    /// last picture stays on the surface until `Core.benchRelease()`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_benchSurface<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        path: JString<'l>,
        surface: JObject<'l>,
    ) -> jstring {
        guard(std::ptr::null_mut(), move || {
            let path = text(&mut env, &path);
            // SAFETY: `env` and `surface` are valid JNI handles for the duration of this call.
            let result = match unsafe {
                ndk::native_window::NativeWindow::from_surface(env.get_raw(), surface.as_raw())
            } {
                Some(window) => bench::run(&path, window)
                    .unwrap_or_else(|e| serde_json::json!({ "error": format!("{e:#}") }).to_string()),
                None => r#"{"error":"no surface"}"#.to_owned(),
            };
            env.new_string(result).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
        })
    }

    /// `Core.benchRelease()`: let the last benchmark run's decoder go.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_benchRelease(
        _env: JNIEnv,
        _class: JClass,
    ) {
        guard((), bench::release)
    }

    /// `Core.useDecoder(mime, name)`: decode `mime` with the decoder called `name`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_useDecoder<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        mime: JString<'l>,
        name: JString<'l>,
    ) {
        guard((), move || {
            let (mime, name) = (text(&mut env, &mime), text(&mut env, &name));
            let mut chosen = decoder::CHOSEN.lock().unwrap();
            chosen.retain(|(m, _)| *m != mime);
            chosen.push((mime, name));
        })
    }

    /// `Core.useDecoderDepth(mime, depth, name)`: decode `mime` at `depth` bits (8 or 10) with `name`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_useDecoderDepth<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        mime: JString<'l>,
        depth: jint,
        name: JString<'l>,
    ) {
        guard((), move || {
            let (mime, name) = (text(&mut env, &mime), text(&mut env, &name));
            let key = format!("{mime}:{depth}");
            let mut chosen = decoder::CHOSEN.lock().unwrap();
            chosen.retain(|(m, _)| *m != key);
            chosen.push((key, name));
        })
    }

    /// `Core.hasConfigure(handle)`: whether the host supports in-place display/codec reconfiguration.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_hasConfigure(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
    ) -> jboolean {
        guard(0, || {
            get_handle(h).is_some_and(|h| h.client.host_features.iter().any(|f| f == "configure"))
                as jboolean
        })
    }

    /// `Core.configure(handle, width, height, scale, refresh, placement, decoders)`: reconfigure
    /// display and/or decoders in place without dropping the session. Empty `decoders` leaves them
    /// unchanged; `width <= 0` leaves display unchanged.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_configure<'l>(
        mut env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
        width: jint,
        height: jint,
        scale: jfloat,
        refresh: jint,
        placement: jint,
        decoders: JString<'l>,
    ) -> jboolean {
        guard(0, move || {
            let decoders = text(&mut env, &decoders);
            let Some(handle) = get_handle(h) else { return 0 };
            if !handle.client.host_features.iter().any(|f| f == "configure") {
                return 0;
            }
            let display = (width > 0 && height > 0).then(|| Display {
                width: width as u32,
                height: height as u32,
                scale,
                refresh: refresh.max(1) as u32,
                placement: parse_placement(placement),
                hdr: false,
                headroom: 0.0,
            });
            let modes =
                if decoders.trim().is_empty() { None } else { Some(parse_modes(&decoders)) };
            if display.is_none() && modes.is_none() {
                return 0;
            }
            handle
                .gaming
                .lock()
                .unwrap()
                .on_manual_configure(display.as_ref(), modes.as_deref());
            handle.client.send_message(Message::Configure {
                display,
                bitrate: None,
                decoders: modes,
                adapt: None,
                gaming: None,
            });
            1
        })
    }

    /// `Core.setGamingMode(handle, on, width, height, refresh, currentBitrate)`: toggle live
    /// Gaming Mode 2.0 via `compute_gaming_plan` and `Message::Configure { ..., gaming: Some(on) }`,
    /// saving and restoring original display, decoders, and bitrate cap cleanly on `on == false`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_setGamingMode(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        on: jboolean,
        width: jint,
        height: jint,
        refresh: jint,
        current_bitrate: jint,
    ) -> jboolean {
        guard(0, || {
            let Some(handle) = get_handle(h) else { return 0 };
            let hdr_active = handle.stream_hdr.load(Ordering::Relaxed);
            let media_codec_8bit = decoder::has_8bit_decoder();
            let mut gaming = handle.gaming.lock().unwrap();
            wan::apply_gaming_mode(
                &handle.client,
                &mut gaming,
                on != 0,
                width,
                height,
                refresh,
                current_bitrate,
                hdr_active,
                media_codec_8bit,
            ) as jboolean
        })
    }

    /// `Core.sendVsyncPhase(handle, nextVsyncNanos, periodMicros)`: convert Android
    /// `Choreographer` `frameTimeNanos` / next-vsync timestamp (`System.nanoTime()` /
    /// `CLOCK_MONOTONIC`) onto host session time and send `VsyncDatagram` (`vsync_phase_v1`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_sendVsyncPhase(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        next_vsync_nanos: jlong,
        period_micros: jint,
    ) -> jboolean {
        guard(0, || {
            let Some(handle) = get_handle(h) else { return 0 };
            let now_nanos = sound::monotonic_ns();
            wan::send_client_vsync_phase(&handle.client, next_vsync_nanos, now_nanos, period_micros)
                as jboolean
        })
    }

    /// `Core.sound(handle, on)`: ask the host for its sound and play it, or stop.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_sound(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        on: jboolean,
    ) {
        guard((), || {
            let Some(handle) = get_handle(h) else { return };
            // Nothing of a feature goes to a host that doesn't list it.
            if !handle.client.host_features.iter().any(|f| f == "sound") {
                return;
            }
            let on = on != 0;
            // The player first, so that the first packets find it.
            handle.sound.set(on);
            handle.client.send_message(Message::Sound { on, channels: 0 });
            log::info!("sound {}", if on { "on" } else { "off" });
        })
    }

    /// `Core.soundMuted(handle, muted)`: another app has the sound for now (a call): play silence
    /// meanwhile, without telling the host.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_soundMuted(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        muted: jboolean,
    ) {
        guard((), || {
            let Some(handle) = get_handle(h) else { return };
            handle.sound.muted.store(muted != 0, Ordering::Relaxed);
            if let Some(p) = handle.sound.player.lock().unwrap().as_ref() {
                p.mute(muted != 0);
            }
        })
    }

    /// `Core.soundStats(handle)`: null when no sound plays, else [packets played, concealed, late,
    /// skipped, µs held in the playout buffer, µs from AAudio to the ear (-1 not known), underruns,
    /// AAudio's buffer in frames, its burst in frames, 1 if exclusive (MMAP) and low-latency, the
    /// loudest sample played since the last call in thousandths, the playout buffer's depth in
    /// frames of 10 ms, packets recovered via RED].
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_soundStats<'l>(
        env: JNIEnv<'l>,
        _class: JClass<'l>,
        h: jlong,
    ) -> jlongArray {
        guard(std::ptr::null_mut(), || {
            let Some(handle) = get_handle(h) else { return std::ptr::null_mut() };
            let player = handle.sound.player.lock().unwrap();
            let Some(p) = player.as_ref() else { return std::ptr::null_mut() };
            let f = p.figures();
            let values = [
                f.played as i64,
                f.concealed as i64,
                f.late as i64,
                f.skipped as i64,
                f.held_us,
                f.output_us,
                f.underruns as i64,
                f.buffer_frames as i64,
                f.burst_frames as i64,
                (f.exclusive && f.low_latency) as i64,
                (f.peak * 1000.0) as i64,
                f.depth as i64,
                f.red_recovered as i64,
            ];
            let Ok(array) = env.new_long_array(values.len() as i32) else {
                return std::ptr::null_mut();
            };
            let _ = env.set_long_array_region(&array, 0, &values);
            array.into_raw()
        })
    }

    /// `Core.hasSound(handle)`: whether the host can send its sound (it lists `sound`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_hasSound(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
    ) -> jboolean {
        guard(0, || {
            get_handle(h).is_some_and(|h| h.client.host_features.iter().any(|f| f == "sound"))
                as jboolean
        })
    }

    /// `Core.hasGamepad(handle)`: whether the host takes game controllers (it lists `gamepad`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_hasGamepad(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
    ) -> jboolean {
        guard(0, || get_handle(h).is_some_and(|h| h.client.host_has_gamepad()) as jboolean)
    }

    /// `Core.gamepad(handle, pad, connected, buttons, lt, rt, lx, ly, rx, ry)`: the whole state of
    /// one controller (docs/PROTOCOL.md, "Game controllers"): buttons in XInput's bits, triggers 0
    /// to 1, sticks -1 to 1 with right and up positive.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_ruxn_remoteman_Core_gamepad(
        _env: JNIEnv,
        _class: JClass,
        h: jlong,
        pad: jint,
        connected: jboolean,
        buttons: jint,
        left_trigger: jfloat,
        right_trigger: jfloat,
        left_x: jfloat,
        left_y: jfloat,
        right_x: jfloat,
        right_y: jfloat,
    ) {
        guard((), || {
            let Some(handle) = get_handle(h) else { return };
            handle.keyframe_if_wanted();
            let event = if connected != 0 {
                Event::Gamepad { pad: pad.clamp(0, 3) as u8, flags: 1, buttons: buttons as u16, left_trigger, right_trigger, left_x, left_y, right_x, right_y }
            } else {
                Event::Gamepad { pad: pad.clamp(0, 3) as u8, flags: 0, buttons: 0, left_trigger: 0.0, right_trigger: 0.0, left_x: 0.0, left_y: 0.0, right_x: 0.0, right_y: 0.0 }
            };
            handle.client.send(event);
        })
    }
}

#[cfg(target_os = "android")]
pub use jni_bridge::*;
