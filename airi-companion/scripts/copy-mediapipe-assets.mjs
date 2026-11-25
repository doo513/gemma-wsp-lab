import { copyFile, mkdir } from 'node:fs/promises'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const packageRoot = resolve(projectRoot, 'node_modules/@mediapipe/tasks-decision')
const publicRoot = resolve(projectRoot, 'web/public/mediapipe')

await mkdir(publicRoot, { recursive: true })

await copyFile(
  resolve(packageRoot, 'decision_bundle.mjs'),
  resolve(publicRoot, 'decision_bundle.mjs'),
)

const audioRoot = resolve(projectRoot, 'node_modules/@mediapipe/tasks-audio')
await mkdir(resolve(publicRoot, 'audio'), { recursive: true })
for (const file of ['audio_bundle.js','wasm/audio_wasm_internal.js','wasm/audio_wasm_internal.wasm']) {
  await copyFile(resolve(audioRoot, file), resolve(publicRoot, 'audio', file.split('/').pop()))
}
