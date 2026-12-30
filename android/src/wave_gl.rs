//! Фон «Моей волны»: шейдер рисуется под интерфейсом Slint.
//! Картинка размытая, поэтому считается в текстуре втрое меньше экрана и растягивается:
//! пикселей в 9 раз меньше, а на глаз разницы нет. Оригинал считает каждый пиксель экрана.
//!
//! Пока играет музыка, пятно движется, и на экране перерисовывается только его место.

use crate::mood::{self, Palette, WaveMood};
use crate::pulse::{self, Beat};
use glow::HasContext;
use i_slint_renderer_skia::Underlay;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;
use yamusic_core::audio::output::TAP;
use yamusic_core::config::log;

/// Во сколько раз текстура волны меньше экрана по каждой стороне.
const DOWNSCALE: i32 = 3;
/// Сдвиг центра сцены: у оригинала пятно стоит над заголовком, а не посреди экрана.
const SCENE_OFFSET_Y: f32 = -0.225;
/// Плавность смены цветов и скорости.
const TRANSITION_MS: f32 = 1000.0;
/// Минимальный и добавочный темп течения волны, когда играет музыка.
const BASE_PLAY_SPEED: f32 = 0.36;
const ENERGY_SPEED: f32 = 0.42;
const AUDIO_SPEED: f32 = 0.40;
/// Секунд времени шейдера за секунду на паузе: спокойное течение волны.
const IDLE_MOTION_SPEED: f32 = 0.2;

/// Сглаженный трёхполосный отклик волны на живой поток звука из `TAP` без аллокаций.
#[derive(Default)]
struct AudioMeter {
    last_writes: u32,
    bands: [f32; 3],
}

impl AudioMeter {
    fn sample(&mut self, playing: bool, dt: f32) -> [f32; 3] {
        let dt = dt.clamp(0.0, 0.1);
        if !playing {
            let decay = (-dt * 8.0).exp();
            for b in &mut self.bands {
                *b *= decay;
                if *b < 1e-4 {
                    *b = 0.0;
                }
            }
            return self.bands;
        }
        let (writes, s, _) = TAP.snapshot();
        if writes == self.last_writes {
            let decay = (-dt * 5.0).exp();
            for b in &mut self.bands {
                *b *= decay;
            }
            return self.bands;
        }
        self.last_writes = writes;
        // 32 сэмпла (~0,7 мс): среднее по 8 сэмплам ловит низ/громкость, разности 4-сэмпловых блоков — середину, соседние — верх.
        let mut block8 = [0.0f32; 4];
        for (k, chunk) in s.chunks_exact(8).enumerate() {
            block8[k] = chunk.iter().sum::<f32>() * 0.125;
        }
        let low = (block8.iter().map(|v| v.abs()).sum::<f32>() * 0.25 * 2.4).clamp(0.0, 1.0);

        let mut block4 = [0.0f32; 8];
        for (k, chunk) in s.chunks_exact(4).enumerate() {
            block4[k] = chunk.iter().sum::<f32>() * 0.25;
        }
        let mid_sq: f32 = block4.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>() / 7.0;
        let mid = (mid_sq.sqrt() * 3.2).clamp(0.0, 1.0);

        let high_sq: f32 = s.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>() / 31.0;
        let high = (high_sq.sqrt() * 3.6).clamp(0.0, 1.0);

        let target = [low, mid, high];
        let attack = 1.0 - (-dt * 18.0).exp();
        let release = 1.0 - (-dt * 6.0).exp();
        for (cur, tgt) in self.bands.iter_mut().zip(target) {
            let t = if tgt.is_finite() { tgt } else { 0.0 };
            let k = if t > *cur { attack } else { release };
            *cur += (t - *cur) * k;
        }
        self.bands
    }
}

/// Шейдер волны.
pub struct Scene {
    pub fragment: String,
    /// Дальше от центра, в долях высоты экрана, пятно не заходит. `None`: неизвестно.
    pub reach: Option<f32>,
    /// Время шейдера. Пока музыка стоит, стоит и оно: картинка неподвижна и не тратит процессор.
    pub time: Cell<f32>,
}

impl Scene {
    pub fn own() -> Self {
        Scene { fragment: include_str!("wave.frag").into(), reach: Some(0.32), time: random_start().into() }
    }

    pub fn original(fragment: String) -> Self {
        Scene { fragment, reach: None, time: random_start().into() }
    }

    /// До какой доли высоты экрана, считая сверху, что-то движется.
    fn bottom(&self) -> f32 {
        self.reach.map_or(1.0, |reach| (0.5 + SCENE_OFFSET_Y + reach).min(1.0))
    }
}

const VERTEX: &str = "attribute vec2 a_position;
varying vec2 v_uv;
void main() {
    v_uv = a_position * 0.5 + 0.5;
    gl_Position = vec4(a_position, 0.0, 1.0);
}
";

const BLIT: &str = "precision mediump float;
varying vec2 v_uv;
uniform sampler2D u_tex;
void main() {
    gl_FragColor = texture2D(u_tex, v_uv);
}
";

/// Значение, плавно идущее к цели по AccelerateDecelerate, как анимации оригинала.
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    end: Instant,
    ms: f32,
}

impl Tween {
    fn new(v: f32, now: Instant) -> Tween {
        Tween { from: v, to: v, start: now, end: now, ms: 1.0 }
    }

    #[inline]
    fn done(&self, now: Instant) -> bool {
        now >= self.end
    }

    fn go(&mut self, to: f32, ms: f32, now: Instant) {
        self.from = self.get(now);
        self.to = to;
        self.start = now;
        self.ms = ms;
        self.end = now + std::time::Duration::from_secs_f32(ms / 1000.0);
    }

    fn get(&self, now: Instant) -> f32 {
        if now >= self.end {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 / self.ms).clamp(0.0, 1.0);
        let eased = ((t + 1.0) * std::f32::consts::PI).cos() / 2.0 + 0.5;
        self.from + (self.to - self.from) * eased
    }
}

/// Без плавности переход кончается, не начавшись: каждый его кадр рисуется целиком.
fn eased(ms: f32, eases: bool) -> f32 {
    if eases { ms } else { 0.0 }
}

struct Target {
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    width: i32,
    height: i32,
}

struct Uniforms {
    time: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    blobs_alpha: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    offset_x: Option<glow::UniformLocation>,
    offset_y: Option<glow::UniformLocation>,
    scale: Option<glow::UniformLocation>,
    audio: Option<glow::UniformLocation>,
    background: Option<glow::UniformLocation>,
    gradient: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    react: Option<glow::UniformLocation>,
    rotation: Option<glow::UniformLocation>,
    interaction: Option<glow::UniformLocation>,
    point: Option<glow::UniformLocation>,
    horizontal: Option<glow::UniformLocation>,
    volume: Option<glow::UniformLocation>,
}

/// Функции GLES 2.0 для сохранения и восстановления vertex attrib 0, когда VAO недоступен.
struct Es2Attrib0 {
    get_iv: unsafe extern "system" fn(u32, u32, *mut i32),
    get_ptr: unsafe extern "system" fn(u32, u32, *mut *mut std::ffi::c_void),
    set_ptr: unsafe extern "system" fn(u32, i32, u32, u8, i32, *const std::ffi::c_void),
}

impl Es2Attrib0 {
    /// # Safety
    /// `load` должен возвращать указатели на функции текущего GL-контекста.
    unsafe fn load(mut load: impl FnMut(&std::ffi::CStr) -> *const std::ffi::c_void) -> Option<Self> {
        let p_iv = load(c"glGetVertexAttribiv");
        let p_ptr = load(c"glGetVertexAttribPointerv");
        let p_set = load(c"glVertexAttribPointer");
        if p_iv.is_null() || p_ptr.is_null() || p_set.is_null() {
            return None;
        }
        // SAFETY: имена и сигнатуры входят в ядро OpenGL ES 2.0 и проверены на ненулевой адрес.
        Some(Self {
            get_iv: unsafe { std::mem::transmute(p_iv) },
            get_ptr: unsafe { std::mem::transmute(p_ptr) },
            set_ptr: unsafe { std::mem::transmute(p_set) },
        })
    }

    unsafe fn save(&self) -> Attrib0 {
        let get = |pname: u32| {
            let mut v = 0i32;
            unsafe { (self.get_iv)(0, pname, &mut v) };
            v
        };
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe { (self.get_ptr)(0, glow::VERTEX_ATTRIB_ARRAY_POINTER, &mut ptr) };
        Attrib0 {
            enabled: get(glow::VERTEX_ATTRIB_ARRAY_ENABLED) != 0,
            buffer: get(glow::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
            size: get(glow::VERTEX_ATTRIB_ARRAY_SIZE),
            kind: get(glow::VERTEX_ATTRIB_ARRAY_TYPE) as u32,
            normalized: u8::from(get(glow::VERTEX_ATTRIB_ARRAY_NORMALIZED) != 0),
            stride: get(glow::VERTEX_ATTRIB_ARRAY_STRIDE),
            ptr: ptr as *const std::ffi::c_void,
        }
    }

    unsafe fn restore(&self, gl: &glow::Context, a: &Attrib0) {
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, native(a.buffer).map(glow::NativeBuffer));
            if (1..=4).contains(&a.size) && a.kind != 0 {
                (self.set_ptr)(0, a.size, a.kind, a.normalized, a.stride, a.ptr);
            }
            if a.enabled {
                gl.enable_vertex_attrib_array(0);
            } else {
                gl.disable_vertex_attrib_array(0);
            }
        }
    }
}

struct Attrib0 {
    enabled: bool,
    buffer: i32,
    size: i32,
    kind: u32,
    normalized: u8,
    stride: i32,
    ptr: *const std::ffi::c_void,
}

pub struct Wave {
    gl: glow::Context,
    wave: glow::Program,
    blit: glow::Program,
    blit_tex: Option<glow::UniformLocation>,
    quad: glow::Buffer,
    vao: Option<glow::VertexArray>,
    es2_attrib0: Option<Es2Attrib0>,
    target: Option<Target>,
    /// Размер цели, для которого `make_target` уже не удался, чтобы не утекать текстурами в цикле.
    failed_target: Option<(i32, i32)>,
    u: Uniforms,
    scene: Rc<Scene>,
    /// Размер окна и сдвиг пятна в прошлом кадре.
    place: (u32, u32, i32),
    /// Прошлый кадр с движением: от него отсчитывается ход времени.
    last_tick: Option<Instant>,
    /// Нужно ли пересчитать текстуру волны перед блитом на экран.
    dirty: bool,
    alpha: Tween,
    blobs: Tween,
    from: Palette,
    to: Palette,
    mix: Tween,
    mood: Option<WaveMood>,
    audio: AudioMeter,
    /// Прежний GL-контекст потерян без `RenderingTeardown`: удалять объекты в новом контексте нельзя.
    abandoned: bool,
}

/// Состояние GL, которое Skia держит у себя в кэше: после волны его надо вернуть как было.
struct Saved {
    program: u32,
    array_buffer: u32,
    framebuffer: u32,
    texture: u32,
    active_texture: i32,
    vao: Option<u32>,
    sampler: Option<u32>,
    attrib0: Option<Attrib0>,
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    clear_color: [f32; 4],
    color_mask: [bool; 4],
    blend: bool,
    scissor: bool,
    depth: bool,
    stencil: bool,
    cull: bool,
}

impl Wave {
    /// `eases`: проявить волну плавно, а не сразу.
    ///
    /// # Safety
    /// `gl` должен быть контекстом, который сейчас текущий в этом потоке.
    unsafe fn new(gl: glow::Context, scene: Rc<Scene>, es2_attrib0: Option<Es2Attrib0>, eases: bool) -> Result<Wave, String> {
        let es3 = gl.version().major >= 3;
        if !es3 && es2_attrib0.is_none() {
            return Err("волна: OpenGL ES 2 без glGetVertexAttrib*".into());
        }
        let wave = program(&gl, VERTEX, &scene.fragment)?;
        let blit = match program(&gl, VERTEX, BLIT) {
            Ok(p) => p,
            Err(e) => {
                gl.delete_program(wave);
                return Err(e);
            }
        };
        let quad = match gl.create_buffer() {
            Ok(b) => b,
            Err(e) => {
                gl.delete_program(blit);
                gl.delete_program(wave);
                return Err(e);
            }
        };
        let saved_buffer = gl.get_parameter_i32(glow::ARRAY_BUFFER_BINDING);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad));
        let verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let bytes: Vec<u8> = verts.iter().flat_map(|v| v.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
        gl.bind_buffer(glow::ARRAY_BUFFER, native(saved_buffer).map(glow::NativeBuffer));
        let vao = if es3 {
            match gl.create_vertex_array() {
                Ok(v) => Some(v),
                Err(e) => {
                    gl.delete_buffer(quad);
                    gl.delete_program(blit);
                    gl.delete_program(wave);
                    return Err(e);
                }
            }
        } else {
            None
        };
        let loc = |name: &str| gl.get_uniform_location(wave, name);
        let u = Uniforms {
            time: loc("vTime"),
            alpha: loc("vAlpha"),
            blobs_alpha: loc("vBlobsAlpha"),
            size: loc("vScreenSize"),
            offset_x: loc("vSceneOffsetX"),
            offset_y: loc("vSceneOffsetY"),
            scale: loc("vSceneScale"),
            audio: loc("vAudio"),
            background: loc("vColorBackground"),
            gradient: loc("vColorBackgroundGradient"),
            color: loc("vColor"),
            react: loc("vReact"),
            rotation: loc("vRotation"),
            interaction: loc("vInteraction"),
            point: loc("vInteractionPoint"),
            horizontal: loc("vGradientHorizontal"),
            volume: loc("vVolumeBackgroundEnabled"),
        };
        let blit_tex = gl.get_uniform_location(blit, "u_tex");
        let now = Instant::now();
        let palette = mood::palette(None);
        let mut alpha = Tween::new(0.01, now);
        alpha.go(1.0, eased(220.0, eases), now);
        let mut blobs = Tween::new(0.01, now);
        blobs.go(1.0, eased(320.0, eases), now);
        Ok(Wave {
            gl,
            wave,
            blit,
            blit_tex,
            quad,
            vao,
            es2_attrib0: if es3 { None } else { es2_attrib0 },
            target: None,
            failed_target: None,
            u,
            scene,
            place: (0, 0, 0),
            last_tick: None,
            dirty: true,
            alpha,
            blobs,
            from: palette,
            to: palette,
            mix: Tween::new(1.0, now),
            mood: None,
            audio: AudioMeter::default(),
            abandoned: false,
        })
    }

    /// Сменился трек: цвета переходят к новым, при `eases` плавно. Вернёт true, если надо перерисовать.
    pub fn set_mood(&mut self, mood: Option<WaveMood>, eases: bool) -> bool {
        if mood == self.mood {
            return false;
        }
        let now = Instant::now();
        self.from = self.palette(now);
        self.to = mood::palette(mood);
        self.mix = Tween::new(0.0, now);
        self.mix.go(1.0, eased(TRANSITION_MS, eases), now);
        self.mood = mood;
        self.dirty = true;
        true
    }

    /// Что изменится под интерфейсом в кадре. `moves`: пора сдвинуть пятно.
    fn changes(&self, place: (u32, u32, i32), moves: bool, scale: f32, animating: bool) -> Underlay {
        if self.dirty || animating || self.place != place {
            return Underlay::Whole;
        }
        if !moves {
            return Underlay::Still;
        }
        Underlay::Changed { top: 0.0, bottom: place.1 as f32 / scale * self.scene.bottom() }
    }

    fn animating(&self, now: Instant) -> bool {
        !(self.mix.done(now) && self.alpha.done(now) && self.blobs.done(now))
    }

    fn palette(&self, now: Instant) -> Palette {
        if self.mix.done(now) {
            return self.to;
        }
        let k = self.mix.get(now);
        let mut out = self.to;
        for (o, (a, b)) in out.iter_mut().zip(self.from.iter().zip(self.to.iter())) {
            for i in 0..3 {
                o[i] = a[i] + (b[i] - a[i]) * k;
            }
        }
        out
    }

    /// Нарисовать волну на частях окна `region`, как их берёт `glScissor`. Окно и сдвиг центра
    /// пятна по горизонтали в `place`, в пикселях, время кадра в `now`.
    /// Возвращает `true`, если переход ещё не завершился и нужен следующий кадр.
    ///
    /// # Safety
    /// Вызывать только из колбэка отрисовки Slint, где контекст GL текущий.
    pub unsafe fn draw(&mut self, place: (u32, u32, i32), region: &[[i32; 4]], moves: bool, playing: bool, now: Instant, animating: bool) -> bool {
        let (width, height, shift) = place;
        if width == 0 || height == 0 {
            return false;
        }
        self.place = place;
        let dt = if moves {
            self.last_tick.replace(now).map_or(0.0, |last| now.duration_since(last).as_secs_f32().min(0.1))
        } else {
            0.0
        };
        let audio = self.audio.sample(playing && moves, dt);
        if moves && dt > 0.0 {
            let speed = if playing {
                let energy = self.mood.map_or(0.5, |m| m.energy);
                BASE_PLAY_SPEED + ENERGY_SPEED * energy + AUDIO_SPEED * audio[0]
            } else {
                IDLE_MOTION_SPEED
            };
            self.scene.time.set(self.scene.time.get() + dt * speed);
        }

        let saved = self.save();
        let gl = &self.gl;
        // Со сдвигом кадр волны шире экрана, чтобы его центр встал куда надо, а края не обрезались.
        let (w, h) = (width as i32 + 2 * shift.abs(), height as i32);
        let left = shift.min(0) * 2;
        let (tw, th) = ((w / DOWNSCALE).max(1), (h / DOWNSCALE).max(1));
        if self.target.as_ref().is_none_or(|t| t.width != tw || t.height != th) {
            if self.failed_target == Some((tw, th)) {
                self.dirty = false;
                self.restore(&saved);
                return false;
            }
            if let Some(old) = self.target.take() {
                gl.delete_framebuffer(old.fbo);
                gl.delete_texture(old.tex);
            }
            match make_target(gl, tw, th) {
                Ok(t) => {
                    self.target = Some(t);
                    self.failed_target = None;
                    self.dirty = true;
                }
                Err(e) => {
                    log(format!("волна: {e}"));
                    self.failed_target = Some((tw, th));
                    self.dirty = false;
                    self.restore(&saved);
                    return false;
                }
            }
        }
        let Some(target) = &self.target else {
            self.dirty = false;
            self.restore(&saved);
            return false;
        };

        gl.disable(glow::BLEND);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::STENCIL_TEST);
        gl.disable(glow::CULL_FACE);
        gl.color_mask(true, true, true, true);
        if let Some(vao) = self.vao {
            gl.bind_vertex_array(Some(vao));
        }
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.quad));
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);

        // Волна в маленькую текстуру: при неподвижной картинке пересчёт шейдера не нужен.
        if self.dirty || moves || animating {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.fbo));
            gl.viewport(0, 0, tw, th);
            if !self.dirty && !animating {
                // Ниже пятна всё осталось прежним.
                let moving = (th as f32 * self.scene.bottom()).ceil() as i32;
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(0, th - moving, tw, moving);
            }
            gl.use_program(Some(self.wave));
            let u = &self.u;
            gl.uniform_1_f32(u.time.as_ref(), self.scene.time.get());
            gl.uniform_1_f32(u.alpha.as_ref(), self.alpha.get(now));
            gl.uniform_1_f32(u.blobs_alpha.as_ref(), self.blobs.get(now));
            gl.uniform_2_f32(u.size.as_ref(), tw as f32, th as f32);
            gl.uniform_1_f32(u.offset_x.as_ref(), 0.0);
            gl.uniform_1_f32(u.offset_y.as_ref(), SCENE_OFFSET_Y);
            gl.uniform_1_f32(u.scale.as_ref(), 1.0);
            gl.uniform_1_f32_slice(u.audio.as_ref(), &audio);
            gl.uniform_3_f32(u.background.as_ref(), 0.0, 0.0, 0.0);
            gl.uniform_3_f32(u.gradient.as_ref(), 0.0, 0.0, 0.0);
            let palette = self.palette(now);
            let mut colors = [0.0f32; 18];
            for (i, c) in palette.iter().enumerate() {
                colors[i * 3..i * 3 + 3].copy_from_slice(c);
            }
            gl.uniform_3_f32_slice(u.color.as_ref(), &colors);
            gl.uniform_1_f32_slice(u.react.as_ref(), &[audio[0] * 0.6, audio[1] * 0.5, audio[2] * 0.4]);
            gl.uniform_3_f32_slice(u.rotation.as_ref(), &[-0.3, 0.3, 0.2, -0.3, -0.3, -0.2, -0.3, -0.3, 0.2]);
            gl.uniform_1_f32(u.interaction.as_ref(), 0.0);
            gl.uniform_2_f32(u.point.as_ref(), 0.0, 0.0);
            gl.uniform_1_f32(u.horizontal.as_ref(), 0.0);
            gl.uniform_1_i32(u.volume.as_ref(), 0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            // Если переход ещё идёт, пересчитать ещё раз после его завершения до точного t = 1.0.
            self.dirty = animating;
        }

        // Растянуть на экран с билинейной фильтрацией.
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.viewport(left, 0, w, h);
        gl.enable(glow::SCISSOR_TEST);
        gl.use_program(Some(self.blit));
        gl.active_texture(glow::TEXTURE0);
        if saved.sampler.is_some() {
            gl.bind_sampler(0, None);
        }
        gl.bind_texture(glow::TEXTURE_2D, Some(target.tex));
        gl.uniform_1_i32(self.blit_tex.as_ref(), 0);
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        for &[x, y, width, height] in region {
            gl.scissor(x, y, width, height);
            // Видеочип не читает из памяти то, что сейчас закрасят целиком.
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }

        self.restore(&saved);
        self.dirty || animating
    }

    unsafe fn save(&self) -> Saved {
        let gl = &self.gl;
        let int = |p| gl.get_parameter_i32(p);
        let mut viewport = [0; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        let mut scissor_box = [0; 4];
        gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor_box);
        let mut clear_color = [0.0; 4];
        gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut clear_color);
        let color_mask = gl.get_parameter_bool_array(glow::COLOR_WRITEMASK);
        let es3 = self.vao.is_some();
        let active_texture = int(glow::ACTIVE_TEXTURE);
        gl.active_texture(glow::TEXTURE0);
        let saved = Saved {
            program: int(glow::CURRENT_PROGRAM) as u32,
            array_buffer: int(glow::ARRAY_BUFFER_BINDING) as u32,
            framebuffer: int(glow::FRAMEBUFFER_BINDING) as u32,
            texture: int(glow::TEXTURE_BINDING_2D) as u32,
            active_texture,
            vao: es3.then(|| int(glow::VERTEX_ARRAY_BINDING) as u32),
            sampler: es3.then(|| int(glow::SAMPLER_BINDING) as u32),
            attrib0: self.es2_attrib0.as_ref().map(|api| api.save()),
            viewport,
            scissor_box,
            clear_color,
            color_mask,
            blend: gl.is_enabled(glow::BLEND),
            scissor: gl.is_enabled(glow::SCISSOR_TEST),
            depth: gl.is_enabled(glow::DEPTH_TEST),
            stencil: gl.is_enabled(glow::STENCIL_TEST),
            cull: gl.is_enabled(glow::CULL_FACE),
        };
        gl.active_texture(active_texture as u32);
        saved
    }

    unsafe fn restore(&self, s: &Saved) {
        let gl = &self.gl;
        let flag = |cap, on: bool| if on { gl.enable(cap) } else { gl.disable(cap) };
        flag(glow::BLEND, s.blend);
        flag(glow::SCISSOR_TEST, s.scissor);
        flag(glow::DEPTH_TEST, s.depth);
        flag(glow::STENCIL_TEST, s.stencil);
        flag(glow::CULL_FACE, s.cull);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, native(s.texture as i32).map(glow::NativeTexture));
        if let Some(sampler) = s.sampler {
            gl.bind_sampler(0, native(sampler as i32).map(glow::NativeSampler));
        }
        gl.active_texture(s.active_texture as u32);
        if let Some(vao) = s.vao {
            gl.bind_vertex_array(native(vao as i32).map(glow::NativeVertexArray));
        } else if let (Some(api), Some(a)) = (&self.es2_attrib0, &s.attrib0) {
            api.restore(gl, a);
        }
        gl.bind_buffer(glow::ARRAY_BUFFER, native(s.array_buffer as i32).map(glow::NativeBuffer));
        gl.use_program(native(s.program as i32).map(glow::NativeProgram));
        gl.bind_framebuffer(glow::FRAMEBUFFER, native(s.framebuffer as i32).map(glow::NativeFramebuffer));
        let [x, y, w, h] = s.viewport;
        gl.viewport(x, y, w, h);
        let [x, y, w, h] = s.scissor_box;
        gl.scissor(x, y, w, h);
        let [r, g, b, a] = s.clear_color;
        gl.clear_color(r, g, b, a);
        let [r, g, b, a] = s.color_mask;
        gl.color_mask(r, g, b, a);
    }
}

impl Drop for Wave {
    fn drop(&mut self) {
        if self.abandoned {
            return;
        }
        // SAFETY: Slint зовёт RenderingTeardown, пока контекст ещё текущий.
        unsafe {
            if let Some(t) = self.target.take() {
                self.gl.delete_framebuffer(t.fbo);
                self.gl.delete_texture(t.tex);
            }
            if let Some(vao) = self.vao {
                self.gl.delete_vertex_array(vao);
            }
            self.gl.delete_buffer(self.quad);
            self.gl.delete_program(self.wave);
            self.gl.delete_program(self.blit);
        }
    }
}

fn native(id: i32) -> Option<std::num::NonZeroU32> {
    std::num::NonZeroU32::new(id as u32)
}

/// Оригинал берёт случайное начало от 0 до 600, иначе после каждого запуска волна одна и та же.
fn random_start() -> f32 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    (nanos % 600) as f32
}

unsafe fn program(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, String> {
    let p = gl.create_program()?;
    let mut shaders = Vec::new();
    let built = build_program(gl, p, [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, fragment)], &mut shaders);
    for s in shaders {
        if built.is_ok() {
            gl.detach_shader(p, s);
        }
        gl.delete_shader(s);
    }
    if built.is_err() {
        gl.delete_program(p);
    }
    built.map(|()| p)
}

/// Собрать `p`. Созданные шейдеры остаются в `shaders` и при ошибке: удаляет их вызвавший.
unsafe fn build_program(gl: &glow::Context, p: glow::Program, sources: [(u32, &str); 2], shaders: &mut Vec<glow::Shader>) -> Result<(), String> {
    for (kind, src) in sources {
        let s = gl.create_shader(kind)?;
        shaders.push(s);
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            return Err(format!("шейдер не собрался: {}", gl.get_shader_info_log(s)));
        }
        gl.attach_shader(p, s);
    }
    gl.bind_attrib_location(p, 0, "a_position");
    gl.link_program(p);
    if !gl.get_program_link_status(p) {
        return Err(format!("шейдер не слинковался: {}", gl.get_program_info_log(p)));
    }
    Ok(())
}

unsafe fn make_target(gl: &glow::Context, width: i32, height: i32) -> Result<Target, String> {
    let tex = gl.create_texture()?;
    gl.active_texture(glow::TEXTURE0);
    let prev_tex = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        glow::RGBA as i32,
        width,
        height,
        0,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        glow::PixelUnpackData::Slice(None),
    );
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
    gl.bind_texture(glow::TEXTURE_2D, native(prev_tex).map(glow::NativeTexture));
    let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
    let fbo = match gl.create_framebuffer() {
        Ok(fbo) => fbo,
        Err(e) => {
            gl.delete_texture(tex);
            return Err(e);
        }
    };
    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
    let ok = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
    gl.bind_framebuffer(glow::FRAMEBUFFER, native(prev_fbo).map(glow::NativeFramebuffer));
    if !ok {
        gl.delete_framebuffer(fbo);
        gl.delete_texture(tex);
        return Err("framebuffer волны не собрался".into());
    }
    Ok(Target { fbo, tex, width, height })
}

/// Когда пятну пора сдвинуться.
#[derive(Default)]
struct Motion {
    /// Следующий кадр сдвигает пятно.
    due: Cell<bool>,
    /// С каждым кадром экрана.
    each_frame: Cell<bool>,
    /// Волна на паузе: течёт медленнее.
    idle: Cell<bool>,
    /// Нужен ли живой аудиопоток по настройкам и состоянию плеера.
    want_tap: Cell<bool>,
    /// Создан ли сейчас живой OpenGL-объект `Wave`.
    gl_ready: Cell<bool>,
    /// Параметры окна, время и флаг перехода, уже снятые в `underlay_query` в этом же кадре.
    frame: Cell<Option<((u32, u32, i32), Instant, bool)>>,
}

impl Motion {
    fn sync_tap(&self) {
        TAP.listen(self.want_tap.get() && self.gl_ready.get());
    }

    fn set(&self, ui: &crate::App, setting: i32) {
        self.each_frame.set(setting == 3);
        self.idle.set(setting < 0);
        self.due.set(setting != 0);
        self.want_tap.set(setting > 0);
        self.sync_tap();
        pulse::every(Beat::Wave, pulse::pace(setting));
        ui.window().request_redraw();
    }

    fn playing(&self) -> bool {
        !self.idle.get()
    }
}

fn place(ui: &crate::App) -> (u32, u32, i32) {
    let size = ui.window().size();
    (size.width, size.height, (ui.get_wave_shift() * ui.window().scale_factor()).round() as i32)
}

/// Вынесено из горячего колбэка: загрузка таблицы GL (`glow::Context`) держит ~18 КБ стека.
#[cold]
#[inline(never)]
fn setup_wave(
    api: &slint::GraphicsAPI<'_>,
    scene: &Rc<Scene>,
    wave: &RefCell<Option<Wave>>,
    motion: &Motion,
    weak: &slint::Weak<crate::App>,
) {
    // Если прошлый контекст пропал без RenderingTeardown, старые GL-имена трогать нельзя.
    if let Some(mut old) = wave.borrow_mut().take() {
        old.abandoned = true;
    }
    motion.gl_ready.set(false);
    motion.sync_tap();
    let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
        log("волна: рендерер не на OpenGL");
        return;
    };
    // SAFETY: Slint вызывает колбэк с текущим контекстом GL своего окна.
    let gl = unsafe { glow::Context::from_loader_function_cstr(|name| get_proc_address(name)) };
    let es2_attrib0 = (gl.version().major < 3).then(|| unsafe { Es2Attrib0::load(|name| get_proc_address(name)) }).flatten();
    let eases = weak.upgrade().is_some_and(|ui| ui.get_wave_eases());
    match unsafe { Wave::new(gl, scene.clone(), es2_attrib0, eases) } {
        Ok(w) => {
            *wave.borrow_mut() = Some(w);
            motion.gl_ready.set(true);
            motion.sync_tap();
            // На паузе плеер не опрашивают: цвета трека новой сцене надо передать самим.
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_refresh();
                }
            });
        }
        Err(e) => log(format!("волна: {e}")),
    }
}

#[cold]
#[inline(never)]
fn teardown_wave(wave: &RefCell<Option<Wave>>, motion: &Motion) {
    motion.gl_ready.set(false);
    motion.sync_tap();
    *wave.borrow_mut() = None;
}

/// Волна рисуется под интерфейсом перед каждым кадром, пока её видно.
pub fn install_wave(ui: &crate::App, scene: Rc<Scene>, wave: Rc<RefCell<Option<Wave>>>) {
    let motion = Rc::<Motion>::default();
    motion.set(ui, ui.get_wave_pace());
    let (weak, moves) = (ui.as_weak(), motion.clone());
    ui.on_wave_pace_changed(move |setting| {
        if let Some(ui) = weak.upgrade() {
            moves.set(&ui, setting);
        }
    });
    let (weak, moves) = (ui.as_weak(), motion.clone());
    pulse::on(Beat::Wave, move || {
        if let Some(ui) = weak.upgrade() {
            moves.due.set(true);
            ui.window().request_redraw();
        }
    });

    let (shown, below, moves) = (ui.as_weak(), wave.clone(), motion.clone());
    i_slint_renderer_skia::set_underlay_query(move || {
        let Some(ui) = shown.upgrade().filter(|ui| ui.get_wave_visible()) else {
            moves.frame.set(None);
            return Underlay::None;
        };
        let below = below.borrow();
        let Some(w) = below.as_ref() else {
            moves.frame.set(None);
            return Underlay::None;
        };
        let p = place(&ui);
        let now = Instant::now();
        let animating = w.animating(now);
        moves.frame.set(Some((p, now, animating)));
        w.changes(p, moves.due.get(), ui.window().scale_factor(), animating)
    });

    let weak = ui.as_weak();
    let moves = motion.clone();
    let res = ui.window().set_rendering_notifier(move |state, api| match state {
        slint::RenderingState::RenderingSetup => setup_wave(&api, &scene, &wave, &moves, &weak),
        slint::RenderingState::BeforeRendering => {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(w) = wave.borrow_mut().as_mut() {
                let region = i_slint_renderer_skia::underlay_region();
                let (p, now, animating) = moves.frame.take().unwrap_or_else(|| {
                    let now = Instant::now();
                    (place(&ui), now, w.animating(now))
                });
                // SAFETY: в этом состоянии контекст GL окна текущий.
                let unfinished = unsafe { w.draw(p, &region, moves.due.take(), moves.playing(), now, animating) };
                let each_frame = moves.each_frame.get();
                moves.due.set(each_frame);
                if unfinished || each_frame {
                    ui.window().request_redraw();
                }
            }
        }
        slint::RenderingState::RenderingTeardown => teardown_wave(&wave, &moves),
        _ => {}
    });
    if let Err(e) = res {
        motion.gl_ready.set(false);
        motion.sync_tap();
        log(format!("волна: {e:?}"));
    }
}

#[cfg(test)]
#[test]
fn without_easing_a_transition_asks_for_no_frames() {
    let now = Instant::now();
    let mut mix = Tween::new(0.0, now);
    mix.go(1.0, eased(TRANSITION_MS, false), now);
    assert!(mix.done(now) && mix.get(now) == 1.0);
    let mut mix = Tween::new(0.0, now);
    mix.go(1.0, eased(TRANSITION_MS, true), now);
    let later = |ms| now + std::time::Duration::from_millis(ms);
    assert!(!mix.done(later(999)) && mix.done(later(1000)) && mix.get(now) == 0.0);
}

#[cfg(test)]
#[test]
fn only_the_own_scene_is_known_to_end_above_the_cards() {
    assert!((Scene::own().bottom() - 0.595).abs() < 1e-6);
    assert_eq!(Scene::original(String::new()).bottom(), 1.0);
}
