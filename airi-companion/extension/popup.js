'use strict'

const $ = id => document.getElementById(id)

function renderPopupState(st) {
  const badge = $('status-badge')
  const connectBtn = $('connect-btn')
  const disconnectBtn = $('disconnect-btn')
  const info = $('info-box')

  const connected = Boolean(st?.wsStatus?.connected && st?.activeTabId != null)
  disconnectBtn.hidden = !connected && st?.activeTabId == null
  connectBtn.textContent = connected ? '이 탭으로 전환' : '현재 탭 함께 보기'

  if (st?.wsStatus?.error) {
    badge.className = 'badge err'
    badge.textContent = '오류'
    info.textContent = st.wsStatus.error
    return
  }
  if (connected) {
    const m = st.mediaState
    if (!m || m.playerReady === false) {
      badge.className = 'badge off'
      badge.textContent = '영상 대기'
      info.textContent = m?.protectedVideo ? '보호된 영상은 수집하지 않습니다.' : '연결된 탭에서 영상 요소를 기다리고 있습니다.'
      return
    }
    if (m?.isAd) {
      badge.className = 'badge ad'
      badge.textContent = '광고 차단'
    } else {
      badge.className = 'badge live'
      badge.textContent = m?.isLive ? (st.wsStatus.audioCaptureEnabled && st.wsStatus.hasAudio ? 'LIVE · ASR' : 'LIVE · 직결') : m.adaptiveVod ? 'VOD · 장면' : 'VOD · 요청'
    }
    const title = (m?.title || '대기 중').slice(0,70)
    const modeNote = st.wsStatus.audioCaptureEnabled && st.wsStatus.hasAudio
      ? '무자막 라이브 → ASR 폴백 활성'
      : m?.isLive ? '재생 중 최신 화면 확인' : m.adaptiveVod ? '영상 정보와 자막 · 주요 장면 수신' : '제공된 영상 정보와 자막 · 필요할 때만 한 장'
    info.textContent = [title,modeNote,st.warning].filter(Boolean).join('\n')
  } else {
    badge.className = 'badge off'
    badge.textContent = '대기'
    info.textContent = '일반 영상은 첫 장면과 변화를 확인합니다. 옵션을 끄면 요청할 때만 한 장을 보냅니다.'
  }
}

async function refresh() {
  const stored = await chrome.storage.local.get(['bridgeToken', 'allowTabCapture'])
  if (stored.bridgeToken && !$('token-input').value) {
    $('token-input').value = stored.bridgeToken
  }
  if (typeof stored.allowTabCapture === 'boolean') {
    $('audio-perm').checked = stored.allowTabCapture
  }
  const st = await chrome.runtime.sendMessage({ target: 'background', command: 'get_popup_state' }).catch(() => null)
  if (st?.mode) $('mode').value = st.mode
  if (typeof st?.adaptive==='boolean') $('adaptive-vod').checked=st.adaptive
  renderPopupState(st)
}

$('connect-btn').addEventListener('click', async () => {
  const token = $('token-input').value.trim()
  if (!token) {
    $('info-box').textContent = 'AIRI 설정 → 브라우저 확장 브리지에서 토큰을 복사해 먼저 붙여넣어 주세요.'
    $('token-input').focus()
    return
  }
  const allowTabCapture = $('audio-perm').checked
  const cropAllowed = $('crop-perm').checked
  const mode = $('mode').value
  await chrome.storage.local.set({ bridgeToken: token, allowTabCapture })

  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true })
  if (!tab?.id || !/^https?:\/\//i.test(tab.url || '')) {
    $('info-box').textContent = '영상이 있는 웹 탭에서 연결해 주세요.'
    return
  }

  let streamId = null
  if ((allowTabCapture || cropAllowed) && chrome.tabCapture?.getMediaStreamId) {
    try {
      streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: tab.id })
    } catch {}
  }

  const res = await chrome.runtime.sendMessage({
    target: 'background',
    command: 'connect_current_tab',
    tabId: tab.id,
    token,
    streamId, mode, vodPolicy:$('adaptive-vod').checked?'adaptive':'demand', cropAllowed, audioAllowed:allowTabCapture,
  })
  if (!res?.ok) {
    $('info-box').textContent = `연결 실패: ${res?.error || '영상 탭을 새로고침한 뒤 다시 시도해 주세요.'}`
    return
  }
  setTimeout(() => { void refresh() }, 450)
})

$('disconnect-btn').addEventListener('click', async () => {
  await chrome.runtime.sendMessage({ target: 'background', command: 'disconnect' }).catch(() => {})
  void refresh()
})

void refresh()
