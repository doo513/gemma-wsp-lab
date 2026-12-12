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

export function syncDesktopSurfaces(invoke, onError) {
  const ids = ['chat-panel','chat-form','utility-rail','share-badge','tools','connect-hint','mind-strip','attachment-label','toast']
  const elements = ids.map(id=>document.getElementById(id)).filter(Boolean)
  const overlay = document.getElementById('overlay')
  let pending=false, last='', sending=false, dirty=false, reported=false
  async function update() {
    pending=false
    if (sending) { dirty=true; return }
    const surfaces=[]
    if (!overlay.firstElementChild) {
      const scale=window.devicePixelRatio || 1
      for (const el of elements) {
        const rect=el.getBoundingClientRect()
        if (!rect.width || !rect.height || rect.right<=0 || rect.bottom<=0) continue
        const x=Math.floor(rect.left*scale), y=Math.floor(rect.top*scale)
        surfaces.push({x,y,width:Math.ceil(rect.right*scale)-x,height:Math.ceil(rect.bottom*scale)-y,
          radius:Math.round((parseFloat(getComputedStyle(el).borderTopLeftRadius)||0)*scale)})
      }
      if (!surfaces.length) return
    }
    const key=JSON.stringify(surfaces)
    if(key===last) return
    sending=true
    try { await invoke('set_companion_surfaces',{surfaces}); last=key }
    catch(error) { if(!reported) { reported=true; onError(String(error)) } }
    finally { sending=false; if(dirty){dirty=false;schedule()} }
  }
  function schedule() { if(!pending){ pending=true; requestAnimationFrame(update) } }
  const resize=new ResizeObserver(schedule)
  for(const el of elements) resize.observe(el)
  const changes=new MutationObserver(schedule)
  changes.observe(overlay,{childList:true})
  changes.observe(document.querySelector('.companion-shell'),{attributes:true,attributeFilter:['class']})
  for(const el of elements) changes.observe(el,{attributes:true,attributeFilter:['class','hidden']})
  window.addEventListener('resize',schedule)
  window.addEventListener('pagehide',()=>{resize.disconnect();changes.disconnect();window.removeEventListener('resize',schedule)},{once:true})
  schedule()
}
