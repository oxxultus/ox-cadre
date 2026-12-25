use super::*;
use std::{
    ffi::{CString, c_char, c_void},
    io::Write,
    path::Path as FilePath,
    ptr::{null, null_mut},
};

type Handle = *mut c_void;
type Str = *const c_char;
#[repr(C)]
struct Backend {
    name: Str,
    device: i32,
    threads: i32,
}
struct Owned(Handle, unsafe extern "C" fn(Handle));
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

fn open_runtime(archive: &FilePath, dir: &FilePath) -> AnyResult<PathBuf> {
    let spec = library::runtime();
    let bytes = std::fs::read(archive)?;
    use sha2::Digest;
    ensure!(
        spec["size"] == bytes.len()
            && spec["sha256"] == format!("{:x}", sha2::Sha256::digest(&bytes)),
        "Invalid speech runtime"
    );
    if cfg!(windows) {
        zip::ZipArchive::new(std::io::Cursor::new(bytes))?.extract(dir)?;
    } else {
        tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..])).unpack(dir)?;
    }
    Ok(dir.join(spec["library"].as_str().context("No library")?))
}
fn check(status: i32) -> AnyResult<()> {
    ensure!(status == 0, "audio.cpp status {status}");
    Ok(())
}
fn clip(path: &FilePath) -> AnyResult<(Vec<f32>, i32, i32)> {
    let wav = std::fs::read(path)?;
    ensure!(
        wav.len() >= 44
            && &wav[0..4] == b"RIFF"
            && &wav[8..12] == b"WAVE"
            && wav[20..22] == [1, 0]
            && wav[34..36] == [16, 0],
        "Unsupported voice clip"
    );
    let rate = i32::from_le_bytes(wav[24..28].try_into()?);
    let channels = u16::from_le_bytes(wav[22..24].try_into()?) as i32;
    ensure!(
        (1..=2).contains(&channels) && rate > 0,
        "Invalid audio format"
    );
    let mut chunks = &wav[12..];
    while chunks.len() >= 8 {
        let len = u32::from_le_bytes(chunks[4..8].try_into()?) as usize;
        if &chunks[..4] == b"data" {
            let pcm = chunks.get(8..8 + len).context("Bad voice data")?;
            return Ok((
                pcm.chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.)
                    .collect(),
                rate,
                channels,
            ));
        }
        chunks = chunks.get(8 + len + (len % 2)..).context("Bad WAV chunk")?;
    }
    anyhow::bail!("Missing voice samples")
}

fn voice_options(
    m: &Value,
    input: &Input,
    resolve: impl Fn(&Value) -> AnyResult<PathBuf>,
) -> AnyResult<(Value, Option<PathBuf>)> {
    let voices = m["voices"].as_array().context("No voices")?;
    let voice = voices
        .iter()
        .find(|v| v["id"] == input.voice)
        .or_else(|| voices.first())
        .context("No voice")?;
    let mut options = m["options"].clone();
    if m["appliesSpeed"] == true {
        options["speed"] = json!(input.speed.to_string())
    }
    let mut audio = None;
    if voice["clip"].is_object() {
        if let Some(field) = m["clipText"].as_str() {
            options[field] = voice["clip"]["text"].clone()
        }
        audio = Some(resolve(&voice["clip"]["file"])?);
    } else if voice["file"].is_object() {
        options["voice_embedding_file"] = json!(resolve(&voice["file"])?);
    } else if m["voiceOption"] != false {
        options["voice_id"] = voice["id"].clone()
    }
    Ok((options, audio))
}

pub(super) fn run(job: &Value) -> AnyResult<()> {
    let input: Input = serde_json::from_value(job["input"].clone())?;
    let aligning = job["align"].is_object();
    let m = library::definition(&input.model).context("No model")?;
    let resolve = |file: &Value| -> AnyResult<PathBuf> {
        let path = PathBuf::from(
            job["paths"][file["sha256"].as_str().context("Missing digest")?]
                .as_str()
                .context("No file")?,
        );
        local::verify(file, &path)?;
        Ok(path)
    };
    let (archive, path) = if aligning {
        let align = &job["align"];
        let path = PathBuf::from(align["model"].as_str().context("No alignment model")?);
        local::verify(library::aligner_file(), &path)?;
        (
            PathBuf::from(align["runtime"].as_str().context("No runtime")?),
            path,
        )
    } else {
        if m["espeakData"].is_object() {
            resolve(&m["espeakData"])?;
        }
        (resolve(library::runtime())?, resolve(&m["file"])?)
    };
    let path = CString::new(path.to_str().context("Invalid path")?)?;
    let backend = CString::new(library::runtime()["backend"].as_str().unwrap_or("cpu"))?;
    let dir = tempfile::tempdir()?;
    let library = open_runtime(&archive, dir.path())?;
    // Only the pinned, digest-checked runtime is mapped. Handles drop before their library.
    unsafe {
        let lib = libloading::Library::new(library)?;
        macro_rules! api{($name:literal,($($t:ty),*)->$out:ty)=>{*lib.get::<unsafe extern "C" fn($($t),*)->$out>(concat!("audiocpp_",$name,"\0").as_bytes())?}}
        let version = api!("abi_version",()->u32);
        ensure!(version() >> 16 == 0, "Incompatible audio.cpp");
        let mut raw = null_mut();
        let create = api!("registry_create",(Str,*mut Handle)->i32);
        check(create(null(), &mut raw))?;
        let registry = Owned(raw, api!("registry_free",(Handle)->()));
        let load = api!("model_load",(Handle,Str,Handle,Handle,*mut Handle)->i32);
        check(load(
            registry.0,
            path.as_ptr(),
            null_mut(),
            null_mut(),
            &mut raw,
        ))?;
        let model = Owned(raw, api!("model_free",(Handle)->()));
        let supports = api!("model_supports",(Handle,Str,Str)->i32);
        let task = if aligning { c"align" } else { c"tts" };
        let streaming = !aligning && supports(model.0, task.as_ptr(), c"streaming".as_ptr()) == 1;
        let mode = if streaming { c"streaming" } else { c"offline" };
        let create = api!("session_create",(Handle,Str,Str,*const Backend,Handle,*mut Handle)->i32);
        let mut open = |name| {
            create(
                model.0,
                task.as_ptr(),
                mode.as_ptr(),
                &Backend {
                    name,
                    device: 0,
                    threads: 4,
                },
                null_mut(),
                &mut raw,
            )
        };
        if open(backend.as_ptr()) != 0 {
            check(open(c"cpu".as_ptr()))?
        }
        let session = Owned(raw, api!("session_free",(Handle)->()));
        if !aligning {
            let mut out = std::io::stdout().lock();
            out.write_all(&[1])?;
            out.flush()?;
        }
        loop {
            let line;
            let input = if aligning {
                &input
            } else {
                let mut request = String::new();
                if std::io::stdin().read_line(&mut request)? == 0 {
                    break;
                }
                line = serde_json::from_str::<Input>(&request)?;
                ensure!(line.valid() && !line.text.is_empty(), "Bad request");
                &line
            };
            let request = api!("request_create",()->Handle);
            let r = request();
            ensure!(!r.is_null(), "Request unavailable");
            let req = Owned(r, api!("request_free",(Handle)->()));
            let mut text = input.text.clone();
            if !aligning && m["speakable"] == "supertonic" {
                text = text
                    .replace(['–', '‑', '—'], "-")
                    .replace(['“', '”'], "\"")
                    .replace(['‘', '’', '´'], "'")
                    .replace('@', " at ")
                    .replace(['_', '[', ']', '|', '/', '#', '→', '←'], " ");
                text.retain(|c| !matches!(c,'\u{1f1e6}'..='\u{1faff}'|'\u{2600}'..='\u{27bf}'|'\u{fe0f}'|'\u{200d}'))
            }
            let text = CString::new(text)?;
            let language = input
                .language
                .split(['-', '_'])
                .next()
                .unwrap_or("en")
                .to_ascii_lowercase();
            let lang = CString::new(if language == "auto" { "und" } else { &language })?;
            let lang_ptr = if aligning
                || (m["takesLanguage"] != false
                    && m["languages"]
                        .as_array()
                        .is_some_and(|ls| ls.iter().any(|s| s == &language)))
            {
                lang.as_ptr()
            } else {
                null()
            };
            let set = api!("request_set_text",(Handle,Str,Str)->i32);
            check(set(req.0, text.as_ptr(), lang_ptr))?;
            let run = api!("session_run",(Handle,Handle,*mut Handle)->i32);
            let free = api!("result_free",(Handle)->());
            if aligning {
                let pcm = std::fs::read(job["pcm"].as_str().context("Missing audio")?)?;
                let rate = job["rate"].as_u64().context("Missing rate")? as i32;
                ensure!(rate > 0, "Invalid rate");
                let data = pcm
                    .chunks_exact(2)
                    .map(|v| i16::from_le_bytes([v[0], v[1]]) as f32 / 32768.)
                    .collect::<Vec<_>>();
                let set = api!("request_set_audio",(Handle,*const f32,usize,i32,i32)->i32);
                check(set(req.0, data.as_ptr(), data.len(), rate, 1))?;
                check(run(session.0, req.0, &mut raw))?;
                let result = Owned(raw, free);
                let count = api!("result_word_count",(Handle)->usize);
                let read =
                    api!("result_word",(Handle,usize,*mut Str,*mut i64,*mut i64,*mut f32)->i32);
                let mut times = vec![];
                for i in 0..count(result.0).min(32000) {
                    let (mut word, mut start, mut end, mut confidence) = (null(), 0, 0, 0.);
                    check(read(
                        result.0,
                        i,
                        &mut word,
                        &mut start,
                        &mut end,
                        &mut confidence,
                    ))?;
                    times.push([start as f64 / rate as f64, end as f64 / rate as f64]);
                }
                println!("{}", serde_json::to_string(&times)?);
                return Ok(());
            }
            let (options, voice) = voice_options(m, input, resolve)?;
            let option = api!("request_set_option",(Handle,Str,Str)->i32);
            for (k, v) in options.as_object().into_iter().flatten() {
                check(option(
                    req.0,
                    CString::new(k.as_str())?.as_ptr(),
                    CString::new(v.as_str().context("Bad option")?)?.as_ptr(),
                ))?;
            }
            let voice = voice.as_deref().map(clip).transpose()?;
            if let Some((data, rate, ch)) = &voice {
                let set = api!("request_set_voice_audio",(Handle,*const f32,usize,i32,i32)->i32);
                check(set(
                    req.0,
                    data.as_ptr(),
                    data.len() / *ch as usize,
                    *rate,
                    *ch,
                ))?;
            }
            let audio =
                api!("result_audio",(Handle,*mut *const f32,*mut usize,*mut i32,*mut i32)->i32);
            let send = |result: Handle| -> AnyResult<()> {
                ensure!(!result.is_null(), "Empty result");
                let (mut ptr, mut frames, mut rate, mut channels) = (null(), 0, 0, 0);
                check(audio(
                    result,
                    &mut ptr,
                    &mut frames,
                    &mut rate,
                    &mut channels,
                ))?;
                if frames == 0 {
                    return Ok(());
                }
                ensure!(
                    !ptr.is_null()
                        && frames <= 64_000_000
                        && (1..=2).contains(&channels)
                        && (8000..=48000).contains(&rate),
                    "Invalid speech samples"
                );
                let data = std::slice::from_raw_parts(ptr, frames * channels as usize);
                let mut out = std::io::stdout().lock();
                for samples in data.chunks(16384 * channels as usize) {
                    let mono = samples
                        .chunks_exact(channels as usize)
                        .flat_map(|v| {
                            ((v.iter().sum::<f32>() / channels as f32 * 31000.) as i16)
                                .to_le_bytes()
                        })
                        .collect::<Vec<_>>();
                    out.write_all(&rate.to_le_bytes())?;
                    out.write_all(&(mono.len() as u32).to_le_bytes())?;
                    out.write_all(&mono)?;
                    out.flush()?;
                }
                Ok(())
            };
            if streaming {
                let start = api!("stream_start",(Handle,Handle)->i32);
                let next = api!("stream_next_event",(Handle,*mut Handle)->i32);
                let result = api!("event_as_result",(Handle)->Handle);
                let release = api!("event_free",(Handle)->());
                check(start(session.0, req.0))?;
                loop {
                    let mut event = null_mut();
                    check(next(session.0, &mut event))?;
                    if event.is_null() {
                        break;
                    }
                    let event = Owned(event, release);
                    send(result(event.0))?;
                }
            } else {
                check(run(session.0, req.0, &mut raw))?;
                let result = Owned(raw, free);
                send(result.0)?;
            }
            if streaming {
                let reset = api!("stream_reset",(Handle)->i32);
                check(reset(session.0))?;
            }
            let mut output = std::io::stdout().lock();
            output.write_all(&0u32.to_le_bytes())?;
            output.flush()?;
        }
    }
    Ok(())
}
