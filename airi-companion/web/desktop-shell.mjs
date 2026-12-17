// Only the user's chosen, rasterized thumbnail is saved; it is UI state and
// never part of model settings, message content, attachments or tool arguments.
async function thumbnail(file) {
  if (!['image/png','image/jpeg','image/webp','image/gif'].includes(file.type) || file.size > 12 * 1024 * 1024)
    throw Error('12MB 이하의 PNG, JPG, WebP 또는 GIF 이미지를 선택해 주세요.')
  const bitmap = await createImageBitmap(file)
  try {
    const canvas = document.createElement('canvas')
    canvas.width = canvas.height = 192
    const side = Math.min(bitmap.width,bitmap.height)
    const context = canvas.getContext('2d')
    if (!context || !side) throw Error('이미지를 표시할 수 없습니다.')
    context.drawImage(bitmap,(bitmap.width-side)/2,(bitmap.height-side)/2,side,side,0,0,192,192)
    return canvas.toDataURL('image/png')
  } finally { bitmap.close() }
}

function photo(element, value) {
  if (value) element.style.setProperty('--responder-photo','url("' + value + '")')
  else element.style.removeProperty('--responder-photo')
}

export function responderProfile(invoke) {
  let saved = null
  let draft
  let selection = 0
  let decoding = false
  const preview = () => {
    const el = document.querySelector('#responder-profile-preview')
    if (el) {
      const image = draft === undefined ? saved : draft
      el.style.setProperty('--responder-photo',image ? 'url("'+image+'")' : 'var(--profile-default)')
      el.setAttribute('aria-label', image ? '선택한 프로필 사진' : '기본 프로필 이미지')
    }
  }
  return {
    async load() { saved = await invoke('get_responder_avatar'); photo(document.documentElement,saved) },
    begin() { selection++; draft=undefined; decoding=false },
    preview,
    async choose(file) {
      if (!file) return
      const version=++selection
      decoding=true
      try {
        const image = await thumbnail(file)
        if (version === selection) { draft=image; preview() }
      } finally { if (version === selection) decoding=false }
    },
    reset() { selection++; decoding=false; draft=null; preview() },
    async save() {
      if (decoding) throw Error('이미지를 준비하고 있습니다.')
      if (draft === undefined) return
      const value=draft, version=selection
      await invoke('set_responder_avatar',{image:value})
      saved=value
      photo(document.documentElement,value)
      if(version===selection) draft=undefined
    },
  }
}
