use super::*;
use reqwest::RequestBuilder;

const ELEVEN: &str = "https://api.elevenlabs.io";
const ELEVEN_MODEL: &str = "eleven_multilingual_v2";
const OPENROUTER_MODEL: &str = "qwen/qwen-audio-3.0-tts-flash";

async fn authorized(
    app: &App,
    name: &str,
    request: RequestBuilder,
) -> Result<reqwest::Response, Response> {
    let fail = |reason| error(name, reason);
    let source = app.speech.keys().await?[name].take();
    if source.is_null() {
        return Err(fail("missing-key"));
    }
    let key = settings::generators::resolve(app, &source)
        .await
        .map_err(|_| fail("unreadable-key"))?;
    if !valid_key(&key) {
        return Err(fail("unreadable-key"));
    }
    if app.speech.keys().await?[name] != source {
        return Err(fail("key-changed"));
    }
    let request = if name == "elevenlabs" {
        request.header("xi-api-key", key)
    } else {
        request.bearer_auth(key)
    };
    let response = request.send().await.map_err(|_| fail("unavailable"))?;
    match response.status().as_u16() {
        200 => Ok(response),
        401..=403 => Err(fail("rejected-key")),
        429 => Err(fail("rate-limit")),
        404 => Err(fail("model-unavailable")),
        _ => Err(fail("unavailable")),
    }
}
async fn load(app: &App, name: &str) -> Result<Vec<Value>, Response> {
    let client = &app.speech.client;
    let fail = || error(name, "unavailable");
    if name == "openrouter" {
        let catalog = net::json(
            client.get("https://openrouter.ai/api/v1/models?output_modalities=speech"),
            4 * 1024 * 1024,
        )
        .await
        .map_err(|_| fail())?;
        return Ok(catalog["data"]
            .as_array()
            .ok_or_else(fail)?
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let voices = m["supported_voices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                Some(json!({"id":id,"name":m["name"].as_str().unwrap_or(id),"voices":voices}))
            })
            .collect());
    }
    let read = async |url: String| {
        net::read(
            authorized(app, name, client.get(url)).await?,
            4 * 1024 * 1024,
        )
        .await
        .map_err(|_| fail())
    };
    let catalog = read(if name == "xai" {
        "https://api.x.ai/v1/tts/voices".into()
    } else {
        format!("{ELEVEN}/v2/voices?page_size=100")
    })
    .await?;
    let voices = catalog["voices"].as_array().ok_or_else(fail)?;
    let ids = voices
        .iter()
        .filter_map(|v| v["voice_id"].as_str())
        .collect::<Vec<_>>();
    if name == "xai" {
        return Ok(vec![
            json!({"id":"grok-tts","name":"Grok TTS","voices":ids}),
        ]);
    }
    let names: HashMap<_, _> = voices
        .iter()
        .filter_map(|v| Some((v["voice_id"].as_str()?, v["name"].as_str()?)))
        .collect();
    let models = read(format!("{ELEVEN}/v1/models")).await?;
    Ok(models.as_array().ok_or_else(fail)?.iter().filter(|m|m["can_do_text_to_speech"]!=false).filter_map(|m|{
        let id=m["model_id"].as_str()?;
        Some(json!({"id":id,"name":m["name"].as_str().unwrap_or(id),"voices":ids,"voiceNames":names}))
    }).collect())
}

pub(super) async fn catalog(app: &App, name: &str) -> Value {
    let result = load(app, name).await;
    let mut catalog = json!({"defaultModel":"","apiKeyProvider":name,"supportsModelSelection":true,"supportsVoiceSelection":true,"speedAppliedByProvider":name=="xai"});
    if name == "elevenlabs" {
        catalog["wordTimings"] = json!("provider")
    }
    let models = result.unwrap_or_else(|_| {
        catalog["error"] =
            json!("Unable to load voices. Check the provider credentials and connection.");
        vec![]
    });
    catalog["defaultModel"] = json!(match name {
        "xai" => "grok-tts",
        "elevenlabs" => ELEVEN_MODEL,
        _ if models.iter().any(|m| m["id"] == OPENROUTER_MODEL) => OPENROUTER_MODEL,
        _ => models
            .first()
            .and_then(|m| m["id"].as_str())
            .unwrap_or_default(),
    });
    catalog["models"] = json!(models);
    catalog
}

pub(super) async fn request(
    app: &App,
    name: &str,
    input: &Input,
) -> Result<playback::Source, Response> {
    let client = &app.speech.client;
    let req=match name{
        "xai"=>client.post("https://api.x.ai/v1/tts").json(&json!({
            "text":input.text,"voice_id":if input.voice.is_empty(){"eve"}else{&input.voice},"speed":input.speed,
            "language":input.language,"output_format":{"codec":"pcm","sample_rate":24000}
        })),
        "elevenlabs"=>{
            let voice=if input.voice.is_empty(){"JBFqnCBsd6RMkjVDRZzb"}else{&input.voice};
            if !voice.bytes().all(|c|c.is_ascii_alphanumeric()||matches!(c,b'_'|b'-')){return Err(invalid("invalid_command"))}
            client.post(format!("{ELEVEN}/v1/text-to-speech/{voice}/stream/with-timestamps?output_format=mp3_44100_64"))
            .json(&json!({"text":input.text,"model_id":if input.model.is_empty(){ELEVEN_MODEL}else{&input.model}}))
        }
        "openrouter"=>{
            if input.model.is_empty(){return Err(error(name,"model-unavailable"))}
            let mut body=json!({"input":input.text,"model":input.model,"response_format":"pcm"});
            if !input.voice.is_empty(){body["voice"]=json!(input.voice)}
            else if let Some(model)=load(app,name).await?.iter().find(|m|m["id"]==input.model)
                && let Some(voice)=model["voices"][0].as_str(){body["voice"]=json!(voice)}
            client.post("https://openrouter.ai/api/v1/audio/speech").json(&body)
        }
        _=>return Err(invalid("invalid_command"))
    };
    let res = authorized(app, name, req.timeout(Duration::from_secs(180))).await?;
    Ok(playback::Source::Cloud(res, name == "elevenlabs"))
}
