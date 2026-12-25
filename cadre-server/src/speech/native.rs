//! libtranscribe 0.6.0 runs only in the child process. A native crash cannot take down the host.
use super::local;
use anyhow::{Context, Result, ensure};
use libloading::Library;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    ptr,
};

pub(super) fn library() -> Option<PathBuf> {
    let (dir, filename) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("darwin-arm64-metal", "libtranscribe.dylib"),
        ("macos", "x86_64") => ("darwin-x64-cpu", "libtranscribe.dylib"),
        ("linux", "aarch64") => ("linux-arm64-cpu-vulkan", "libtranscribe.so"),
        ("linux", "x86_64") => ("linux-x64-cpu-vulkan", "libtranscribe.so"),
        ("windows", "x86_64") => ("win32-x64-cpu-vulkan", "transcribe.dll"),
        _ => return None,
    };
    let root = std::env::current_exe()
        .ok()?
        .parent()?
        .join("speech-native");
    let mut path = root.join(dir).join(filename);
    if cfg!(debug_assertions) && !path.is_file() {
        path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("node_modules/@transcribe-cpp")
            .join(dir)
            .join(filename)
    }
    path.is_file().then(|| path.canonicalize().ok()).flatten()
}

type Handle = *mut c_void;
#[repr(C)]
struct Load {
    size: u64,
    backend: i32,
    device: Handle,
    no_mmap: u8,
    metadata_only: u8,
}
#[repr(C)]
struct Session {
    size: u64,
    threads: i32,
    kv_type: i32,
    context: i32,
}
#[repr(C)]
struct Run {
    size: u64,
    task: i32,
    timestamps: i32,
    pnc: i32,
    itn: i32,
    diarize: i32,
    language: *const c_char,
    target: *const c_char,
    keep_tags: u8,
    family: Handle,
    drafts: i32,
    vocabulary: Handle,
    words: i32,
    prompt: *const c_char,
    prefix: *const c_char,
    style: i32,
}

pub(crate) fn serve() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = String::new();
    input.by_ref().take(16384).read_line(&mut line)?;
    let init: Value = serde_json::from_str(&line)?;
    let model =
        local::model(init["id"].as_str().context("Missing model")?).context("Unknown model")?;
    let file = Path::new(init["file"].as_str().context("Missing path")?);
    local::verify(model, file)?;
    let path = library().context("Missing native speech library")?;
    let base = CString::new(
        path.parent()
            .unwrap()
            .to_str()
            .context("Invalid native path")?,
    )?;
    let file = CString::new(file.to_str().context("Invalid model path")?)?;
    // The package pins the C ABI. Check its version, sizes and alignment before any native writes.
    // All inputs outlive their calls and the model is freed before unloading its library.
    unsafe {
        let lib = Library::new(&path)?;
        macro_rules! func {
            ($name:literal, $ty:ty) => {
                *lib.get::<$ty>(concat!("transcribe_", $name, "\0").as_bytes())?
            };
        }
        let version = func!("version", unsafe extern "C" fn() -> *const c_char)();
        ensure!(
            !version.is_null() && CStr::from_ptr(version).to_bytes() == b"0.6.0",
            "Wrong speech library version"
        );
        let size = func!("abi_struct_size", unsafe extern "C" fn(i32) -> u64);
        let align = func!("abi_struct_align", unsafe extern "C" fn(i32) -> u64);
        for (id, bytes) in [
            (0, size_of::<Load>()),
            (1, size_of::<Session>()),
            (2, size_of::<Run>()),
            (3, size_of::<StreamParams>()),
            (9, size_of::<Update>()),
            (10, size_of::<Text>()),
        ] {
            ensure!(
                size(id) == bytes as u64 && align(id) == 8,
                "Speech ABI mismatch"
            )
        }
        let init_backends = func!("init_backends", unsafe extern "C" fn(*const c_char) -> i32);
        ensure!(
            init_backends(base.as_ptr()) == 0,
            "Cannot initialize speech backend"
        );
        let mut options: Load = std::mem::zeroed();
        func!("model_load_params_init", unsafe extern "C" fn(*mut Load))(&mut options);
        options.backend = match init["acceleration"].as_str() {
            Some("cpu") => 1,
            Some("gpu:metal") => 2,
            _ => 0,
        };
        let load = func!(
            "model_load_file",
            unsafe extern "C" fn(*const c_char, *const Load, *mut Handle) -> i32
        );
        let free = func!("model_free", unsafe extern "C" fn(Handle));
        let mut handle = ptr::null_mut();
        ensure!(
            load(file.as_ptr(), &options, &mut handle) == 0 && !handle.is_null(),
            "Cannot load model"
        );
        let session_init = func!(
            "session_init",
            unsafe extern "C" fn(Handle, *const Session, *mut Handle) -> i32
        );
        let release = func!("session_free", unsafe extern "C" fn(Handle));
        let run = func!(
            "run",
            unsafe extern "C" fn(Handle, *const f32, i32, *const Run) -> i32
        );
        let full = func!("full_text", unsafe extern "C" fn(Handle) -> *const c_char);
        let mut params: Session = std::mem::zeroed();
        func!("session_params_init", unsafe extern "C" fn(*mut Session))(&mut params);
        params.threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(6) as i32);
        writeln!(output, "ready")?;
        output.flush()?;
        loop {
            line.clear();
            if input.by_ref().take(4096).read_line(&mut line)? == 0 {
                break;
            }
            let request: Value = serde_json::from_str(&line)?;
            let lang = CString::new(request["language"].as_str().unwrap_or("auto"))?;
            let mut args: Run = std::mem::zeroed();
            func!("run_params_init", unsafe extern "C" fn(*mut Run))(&mut args);
            if lang.as_bytes() != b"auto"
                && model["languages"]
                    .as_array()
                    .is_some_and(|l| l.contains(&request["language"]))
            {
                args.language = lang.as_ptr();
            }
            if request["translate"] == true && model["supportsTranslation"] == true {
                args.task = 1;
                args.target = c"en".as_ptr();
            }
            if request["stream"] == true {
                if model["supportsStreaming"] != true {
                    writeln!(output, "false")?;
                    output.flush()?;
                    continue;
                }
                let mut session = ptr::null_mut();
                ensure!(
                    session_init(handle, &params, &mut session) == 0 && !session.is_null(),
                    "Cannot open live session"
                );
                let streams = Live::load(&lib)?;
                let result = streams.record(session, &args, &mut input, &mut output);
                release(session);
                result?;
                continue;
            }
            let count = request["bytes"].as_u64().context("Missing PCM")?;
            ensure!(
                count > 0 && count <= 64 * 1024 * 1024 && count % 2 == 0,
                "Invalid PCM"
            );
            let mut bytes = vec![0; count as usize];
            input.read_exact(&mut bytes)?;
            if bytes.iter().all(|byte| *byte == 0) {
                writeln!(output, "{}", json!({"text":""}))?;
                output.flush()?;
                continue;
            }
            let pcm: Vec<f32> = bytes
                .chunks_exact(2)
                .map(|a| i16::from_le_bytes([a[0], a[1]]) as f32 / 32768.)
                .collect();
            let mut session = ptr::null_mut();
            ensure!(
                session_init(handle, &params, &mut session) == 0 && !session.is_null(),
                "Cannot start dictation"
            );
            let mut text = String::new();
            for samples in pcm.chunks(16_000 * 30) {
                ensure!(
                    run(session, samples.as_ptr(), samples.len() as i32, &args) == 0,
                    "Cannot transcribe"
                );
                let result = full(session);
                if !result.is_null() {
                    if !text.is_empty() {
                        text.push(' ')
                    }
                    text.push_str(CStr::from_ptr(result).to_string_lossy().trim())
                }
            }
            release(session);
            writeln!(output, "{}", json!({"text":text}))?;
            output.flush()?;
        }
        free(handle);
    }
    Ok(())
}

#[repr(C)]
#[derive(Default)]
struct StreamParams {
    size: u64,
    family: *mut c_void,
    commit: i32,
    agreement: u32,
}
#[repr(C)]
#[derive(Default)]
struct Update {
    size: u64,
    changed: bool,
    done: bool,
    revision: i32,
    received: i64,
    committed: i64,
    buffered: i64,
    stable_changed: bool,
    partial_changed: bool,
}
#[repr(C)]
#[derive(Default)]
struct Text {
    size: u64,
    full: *const c_char,
    len: u64,
    stable: *const c_char,
    stable_len: u64,
    partial: *const c_char,
    partial_len: u64,
    offset: u64,
}
struct Live {
    params: unsafe extern "C" fn(*mut StreamParams),
    init: unsafe extern "C" fn(*mut Update),
    init_text: unsafe extern "C" fn(*mut Text),
    begin: unsafe extern "C" fn(Handle, *const Run, *const StreamParams) -> i32,
    feed: unsafe extern "C" fn(Handle, *const f32, i32, *mut Update) -> i32,
    finish: unsafe extern "C" fn(Handle, *mut Update) -> i32,
    get: unsafe extern "C" fn(Handle, *mut Text) -> i32,
}
impl Live {
    unsafe fn load(lib: &Library) -> Result<Self> {
        unsafe {
            Ok(Self {
                params: *lib.get(b"transcribe_stream_params_init\0")?,
                init: *lib.get(b"transcribe_stream_update_init\0")?,
                init_text: *lib.get(b"transcribe_stream_text_init\0")?,
                begin: *lib.get(b"transcribe_stream_begin\0")?,
                feed: *lib.get(b"transcribe_stream_feed\0")?,
                finish: *lib.get(b"transcribe_stream_finalize\0")?,
                get: *lib.get(b"transcribe_stream_get_text\0")?,
            })
        }
    }
    unsafe fn record(
        &self,
        session: Handle,
        args: &Run,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> Result<()> {
        let mut params = StreamParams::default();
        unsafe { (self.params)(&mut params) };
        let active = unsafe { (self.begin)(session, args, &params) } == 0;
        writeln!(output, "{active}")?;
        output.flush()?;
        if !active {
            return Ok(());
        }
        let mut heard = false;
        loop {
            let mut size = [0; 4];
            input.read_exact(&mut size)?;
            let n = u32::from_le_bytes(size) as usize;
            ensure!(n <= 64000 && n.is_multiple_of(2), "Invalid live PCM");
            let mut bytes = vec![0; n];
            input.read_exact(&mut bytes)?;
            heard |= bytes.iter().any(|b| *b != 0);
            let mut update = Update::default();
            unsafe { (self.init)(&mut update) };
            if n > 0 {
                let pcm: Vec<f32> = bytes
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.)
                    .collect();
                ensure!(
                    unsafe { (self.feed)(session, pcm.as_ptr(), pcm.len() as i32, &mut update) }
                        == 0,
                    "ASR stream failed"
                );
            } else if heard {
                ensure!(
                    unsafe { (self.finish)(session, &mut update) } == 0,
                    "ASR finalize failed"
                )
            }
            let mut response = Value::Null;
            if heard && (n == 0 || update.stable_changed || update.partial_changed) {
                let mut text = Text::default();
                unsafe { (self.init_text)(&mut text) };
                ensure!(
                    unsafe { (self.get)(session, &mut text) } == 0,
                    "Cannot read live transcript"
                );
                let copy = |s: *const c_char| {
                    if s.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
                    }
                };
                response = if n == 0 {
                    json!(copy(text.full))
                } else {
                    json!({"committed":copy(text.stable),"tentative":copy(text.partial)})
                }
            } else if n == 0 {
                response = json!("")
            }
            writeln!(output, "{response}")?;
            output.flush()?;
            if n == 0 {
                return Ok(());
            }
        }
    }
}
