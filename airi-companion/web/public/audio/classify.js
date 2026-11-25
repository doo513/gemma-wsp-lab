// Classic worker uses the MediaPipe CPU WASM runtime bundled with the app.
importScripts('/mediapipe/audio/audio_bundle.js')
let model
self.onmessage = async ({ data }) => {
  try {
    if (data.init) {
      const base = new URL('/mediapipe/audio/', self.location.href).href
      model = await Audio.AudioClassifier.createFromOptions({
        wasmLoaderPath: base + 'audio_wasm_internal.js',
        wasmBinaryPath: base + 'audio_wasm_internal.wasm',
      }, {
        baseOptions: { modelAssetPath: new URL('/audio/yamnet.tflite', self.location.href).href, delegate: 'CPU' },
        maxResults: 3, scoreThreshold: 0.2,
      })
      self.postMessage({ ready: true })
      return
    }
    const labels = model.classify(data.samples, 16000)[0]?.classifications[0]?.categories || []
    self.postMessage({ at: data.at, labels: labels.map(item => item.categoryName) })
  } catch (error) { self.postMessage({ error: String(error) }) }
}
