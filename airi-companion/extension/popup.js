'use strict'

const $ = id => document.getElementById(id)

function renderPopupState(st) {
  const badge = $('status-badge')
  const connectBtn = $('connect-btn')
  const disconnectBtn = $('disconnect-btn')
  const info = $('info-box')

  const connected = Boolean(st?.wsStatus?.connected && st?.activeTabId != null)
  disconnectBtn.hidden = !connected && st?.activeTabId == null
  connectBtn.textContent = connected ? '이 탭으로 전환' : '현재 유튜브 탭 연결'

  if (st?.wsStatus?.error) {
    badge.className = 'badge err'
    badge.textContent = '오류'
    info.textContent = st.wsStatus.error
    return
  }
  if (connected) {
    const m = st.mediaState
    if (m?.isAd) {
      badge.className = 'badge ad'
      badge.textContent = '광고 차단'
    } else {
      badge.className = 'badge live'
      badge.textContent = m?.isLive ? (st.wsStatus.audioCaptureEnabled ? 'LIVE · ASR' : 'LIVE · 직결') : 'VOD · 플랫폼'
    }
    const title = m?.title || '대기 중'
    const modeNote = st.wsStatus.audioCaptureEnabled
      ? '무자막 라이브 → ASR 폴백 활성'
      : m?.isLive ? '실시간 영상 · 광고 자동 필터' : '제목·챕터·자막 수신 · 화면은 요청할 때만 한 장'
    info.textContent = `${title}\n${modeNote}`
  } else {
    badge.className = 'badge off'
    badge.textContent = '대기'
    info.textContent = '라이브는 실시간 화면을, 일반 영상은 제목·재생 정보·자막을 보냅니다.'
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
  await chrome.storage.local.set({ bridgeToken: token, allowTabCapture })

  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true })
  if (!tab?.id || !/^https:\/\/(www|m)\.youtube\.com\//i.test(tab.url || '')) {
    $('info-box').textContent = '현재 활성 탭이 YouTube가 아닙니다. YouTube 영상 탭에서 눌러 주세요.'
    return
  }

  let streamId = null
  if (allowTabCapture && chrome.tabCapture?.getMediaStreamId) {
    try {
      streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: tab.id })
    } catch {}
  }

  const res = await chrome.runtime.sendMessage({
    target: 'background',
    command: 'connect_current_tab',
    tabId: tab.id,
    token,
    streamId,
  })
  if (!res?.ok) {
    $('info-box').textContent = `연결 실패: ${res?.error || 'YouTube 탭을 새로고침한 뒤 다시 시도해 주세요.'}`
    return
  }
  setTimeout(() => { void refresh() }, 450)
})

$('disconnect-btn').addEventListener('click', async () => {
  await chrome.runtime.sendMessage({ target: 'background', command: 'disconnect' }).catch(() => {})
  void refresh()
})

void refresh()
