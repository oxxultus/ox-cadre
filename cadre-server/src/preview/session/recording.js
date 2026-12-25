// oxlint-disable no-unused-vars -- Rust invokes start, finish and chunk in separate recorder evaluations.
// A separate blank target keeps the encoder alive across navigations and out of page scripts.
const canvas = document.createElement("canvas");
const context = canvas.getContext("2d", { alpha: false });
const parts = [];
let pending = Promise.resolve();
let recorder, track, output, stopped;
let size = 0;

function draw(jpeg) {
  pending = pending.then(async () => {
    if (recorder?.state === "inactive") return;
    const image = await createImageBitmap(
      await (await fetch("data:image/jpeg;base64," + jpeg)).blob(),
    );
    if (!recorder) {
      const scale = Math.min(1, 1920 / image.width, 1080 / image.height);
      canvas.width = Math.max(2, Math.round(image.width * scale));
      canvas.height = Math.max(2, Math.round(image.height * scale));
    }
    const scale = Math.min(canvas.width / image.width, canvas.height / image.height);
    const width = image.width * scale,
      height = image.height * scale;
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.drawImage(
      image,
      (canvas.width - width) / 2,
      (canvas.height - height) / 2,
      width,
      height,
    );
    image.close();
    track?.requestFrame();
  });
  return pending;
}

async function start(first, limit) {
  await draw(first);
  const stream = canvas.captureStream(0);
  track = stream.getVideoTracks()[0];
  recorder = new MediaRecorder(stream, {
    mimeType: "video/webm;codecs=vp8",
    videoBitsPerSecond: 3000000,
  });
  stopped = new Promise((resolve, reject) => {
    recorder.onstop = resolve;
    recorder.onerror = reject;
  });
  recorder.ondataavailable = ({ data }) => {
    if (size + data.size > limit) {
      if (recorder.state !== "inactive") recorder.stop();
      return;
    }
    parts.push(data);
    size += data.size;
  };
  const ready = new Promise((resolve) => (recorder.onstart = resolve));
  recorder.start(1000);
  await draw(first);
  await ready;
  return true;
}

async function finish(last) {
  if (recorder.state === "recording") {
    const video = track.clone();
    const reader = new MediaStreamTrackProcessor({ track: video }).readable.getReader();
    try {
      await draw(last);
      (await reader.read()).value?.close();
    } finally {
      video.stop();
      await reader.cancel();
    }
  }
  if (recorder.state !== "inactive") recorder.stop();
  await stopped;
  track.stop();
  output = new Blob(parts, { type: "video/webm" });
  return output.size;
}

function chunk(offset, length) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result.split(",")[1]);
    reader.onerror = reject;
    reader.readAsDataURL(output.slice(offset, offset + length));
  });
}
