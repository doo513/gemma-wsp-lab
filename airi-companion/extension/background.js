'use strict'

/**
 * AIRI Companion Bridge — MV3 Background Service Worker
 * Coordinates active watched tab <-> persistent Offscreen Document WebSocket <-> Action Badge.
 */

const OFFSCREEN_URL = 'offscreen.html'

let activeTabId = null
let lastWsStatus = { connected: false, audioCaptureEnabled: false, hasTabStream: false, error: '' }
let lastMediaState = null

async function ensureOffscreenDocument() {
  const contexts = await chrome.runtime.getContexts({
    contextTypes: ['OFFSCREEN_DOCUMENT'],
    documentUrls: [chrome.runtime.getURL(OFFSCREEN_URL)],
  })
  if (contexts.length > 0) return
  await chrome.offscreen.createDocument({
    url: OFFSCREEN_URL,
    reasons: ['USER_MEDIA', 'WEB_RTC'],
    justification: 'Keep localhost WebSocket alive and support optional tabCapture fallback for AIRI Companion.',
  })
}

function updateBadge() {
  if (!activeTabId || !lastWsStatus.connected) {
    chrome.action.setBadgeText({ text: '' })
    return
  }
  if (lastMediaState?.isAd) {
    chrome.action.setBadgeText({ text: 'AD' })
    chrome.action.setBadgeBackgroundColor({ color: '#6b7280' })
    return
  }
  if (lastWsStatus.audioCaptureEnabled) {
    chrome.action.setBadgeText({ text: 'ASR' })
    chrome.action.setBadgeBackgroundColor({ color: '#2563eb' })
    return
  }
  chrome.action.setBadgeText({ text: lastMediaState?.isLive ? 'LIVE' : 'VOD' })
  chrome.action.setBadgeBackgroundColor({ color: '#10b981' })
}

async function disconnectActiveTab() {
  const prevTab = activeTabId
  activeTabId = null
  lastMediaState = null
  if (prevTab != null) {
    chrome.tabs.sendMessage(prevTab, { command: 'stop_capture' }).catch(() => {})
  }
  chrome.runtime.sendMessage({ target: 'offscreen', command: 'disconnect' }).catch(() => {})
  lastWsStatus = { connected: false, audioCaptureEnabled: false, hasTabStream: false, error: '' }
  updateBadge()
}

async function connectTab(tabId, token, streamId = null) {
  if (activeTabId != null && activeTabId !== tabId) {
    chrome.tabs.sendMessage(activeTabId, { command: 'stop_capture' }).catch(() => {})
  }
  activeTabId = tabId
  await ensureOffscreenDocument()
  await chrome.runtime.sendMessage({
    target: 'offscreen',
    command: 'connect',
    token,
    streamId,
  })
  let startRes = await chrome.tabs.sendMessage(tabId, { command: 'start_capture' }).catch(() => null)
  if (!startRes && chrome.scripting?.executeScript) {
    await chrome.scripting.executeScript({ target: { tabId }, files: ['content.js'] }).catch(() => {})
    startRes = await chrome.tabs.sendMessage(tabId, { command: 'start_capture' }).catch(() => null)
  }
  if (!startRes) {
    throw new Error('YouTube 탭에 콘텐츠 스크립트를 연결하지 못했습니다. 탭을 새로고침한 뒤 다시 시도해 주세요.')
  }
  if (startRes?.state) {
    lastMediaState = startRes.state
  }
  updateBadge()
  return { ok: true, tabId }
}

chrome.tabs.onRemoved.addListener(tabId => {
  if (tabId === activeTabId) {
    void disconnectActiveTab()
  }
})

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg?.target !== 'background') return false

  if (msg.command === 'request_frame' && sender.url === chrome.runtime.getURL(OFFSCREEN_URL) && activeTabId) {
    chrome.tabs.sendMessage(activeTabId, {command:'request_frame', videoId:msg.videoId, requestId:msg.requestId}).catch(()=>{})
    sendResponse({ok:true})
    return true
  }
  if (msg.wsStatus) {
    lastWsStatus = { ...lastWsStatus, ...msg.wsStatus }
    updateBadge()
    sendResponse({ ok: true })
    return true
  }

  if (msg.packet && sender.tab?.id === activeTabId) {
    if (msg.packet.type === 'media_state') {
      lastMediaState = msg.packet
      updateBadge()
    }
    chrome.runtime.sendMessage({ target: 'offscreen', command: 'send_packet', packet: msg.packet }).catch(() => {})
    sendResponse({ ok: true })
    return true
  }

  if (msg.tabCropFallback && sender.tab?.id === activeTabId) {
    chrome.runtime.sendMessage({
      target: 'offscreen',
      command: 'tab_crop_fallback',
      tabCropFallback: msg.tabCropFallback,
    }).catch(() => {})
    sendResponse({ ok: true })
    return true
  }

  if (msg.command === 'connect_current_tab') {
    void connectTab(msg.tabId, msg.token, msg.streamId || null)
      .then(res => sendResponse(res))
      .catch(err => sendResponse({ ok: false, error: String(err) }))
    return true
  }

  if (msg.command === 'disconnect') {
    void disconnectActiveTab()
      .then(() => sendResponse({ ok: true }))
      .catch(err => sendResponse({ ok: false, error: String(err) }))
    return true
  }

  if (msg.command === 'get_popup_state') {
    sendResponse({
      activeTabId,
      wsStatus: lastWsStatus,
      mediaState: lastMediaState,
    })
    return true
  }

  return false
})
