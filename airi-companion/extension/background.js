'use strict'

/**
 * AIRI Companion Bridge — MV3 Background Service Worker
 * Coordinates active watched tab <-> persistent Offscreen Document WebSocket <-> Action Badge.
 */

const OFFSCREEN_URL = 'offscreen.html'

let activeTabId = null
let selection = null
const restored = chrome.storage.session.get('watch').then(({watch})=>{
  selection = watch || null
  activeTabId = selection?.tabId ?? null
})
const toBridge = (command,fields={}) => chrome.runtime.sendMessage({target:'offscreen',command,...fields})
const files = ['media-source.js','frame-provider.js','content.js']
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
  if (!lastMediaState?.playerReady) {
    chrome.action.setBadgeText({text:'…'})
    return
  }
  if (lastMediaState?.isAd) {
    chrome.action.setBadgeText({ text: 'AD' })
    chrome.action.setBadgeBackgroundColor({ color: '#6b7280' })
    return
  }
  if (lastWsStatus.audioCaptureEnabled && lastWsStatus.hasAudio) {
    chrome.action.setBadgeText({ text: 'ASR' })
    chrome.action.setBadgeBackgroundColor({ color: '#2563eb' })
    return
  }
  chrome.action.setBadgeText({ text: lastMediaState?.isLive ? 'LIVE' : 'VOD' })
  chrome.action.setBadgeBackgroundColor({ color: '#10b981' })
}

async function disconnectActiveTab() {
  const prev = activeTabId
  selection = null
  activeTabId = null
  lastMediaState = null
  lastWsStatus = {connected:false,audioCaptureEnabled:false,hasTabStream:false,error:''}
  updateBadge()
  if (prev != null) chrome.tabs.sendMessage(prev,{command:'stop_capture'},{frameId:0}).catch(()=>{})
  await Promise.all([chrome.storage.session.remove('watch'),toBridge('disconnect').catch(()=>{})])
}

async function attach(watch) {
  const tab = await chrome.tabs.get(watch.tabId)
  if (selection !== watch || new URL(tab.url).origin !== watch.origin) throw Error('공유할 탭이 바뀌었습니다.')
  const target = {tabId:watch.tabId,frameIds:[0]}
  const [doc] = await chrome.scripting.executeScript({target,files})
  if (!doc?.documentId || selection !== watch) throw Error('영상 페이지에 접근할 수 없습니다.')
  watch.documentId = doc.documentId
  await chrome.storage.session.set({watch})
  if (selection !== watch) return
  const res = await chrome.tabs.sendMessage(watch.tabId,{command:'start_capture',shareId:watch.shareId,
    adaptiveVod:watch.adaptive && lastWsStatus.adaptiveVod===true,
    mode:watch.mode,cropAllowed:watch.cropAllowed,binary:watch.binary},{documentId:watch.documentId})
  if (!res?.ok) throw Error('영상 입력을 시작하지 못했습니다.')
  if (selection === watch) {
    lastMediaState = res.state
    updateBadge()
  }
}

async function connectTab({tabId,token,streamId,mode,vodPolicy,cropAllowed,audioAllowed}) {
  const tab = await chrome.tabs.get(tabId)
  if (!tab.active || !/^https?:\/\//i.test(tab.url || '')) throw Error('활성 웹 탭을 선택해 주세요.')
  if (selection) await disconnectActiveTab()
  await ensureOffscreenDocument()
  // Chrome <=147 serializes messages as JSON. Check actual transport support.
  const probe=await toBridge('probe_binary',{test:new Uint8Array([42]).buffer})
  const watch = {tabId,origin:new URL(tab.url).origin,shareId:crypto.randomUUID(),
    adaptive:vodPolicy==='adaptive',
    mode:['live','vod'].includes(mode)?mode:'auto',binary:probe?.ok===true,
    cropAllowed:!!(cropAllowed && streamId),
    warning:(cropAllowed || audioAllowed) && !streamId ? '탭 캡처 권한을 받지 못해 직접 접근만 사용합니다.' : ''}
  activeTabId=tabId
  selection=watch
  try {
    await toBridge('connect',{token,streamId,shareId:watch.shareId,adaptiveVod:watch.adaptive,audioAllowed:!!audioAllowed,cropAllowed:watch.cropAllowed})
    await attach(watch)
    return {ok:true,tabId}
  } catch (err) {
    if (selection===watch) await disconnectActiveTab()
    throw err
  }
}

chrome.tabs.onRemoved.addListener(id => {
  void restored.then(()=>{ if (id===activeTabId) return disconnectActiveTab() })
})

chrome.tabs.onUpdated.addListener((id,change,tab)=>{
  void restored.then(async()=>{
    const watch=selection
    if (!watch || id!==watch.tabId) return
    if (tab.url && new URL(tab.url).origin!==watch.origin) return disconnectActiveTab()
    if (change.status==='loading') {
      watch.documentId=null
      lastMediaState=null
      await toBridge('suspend',{shareId:watch.shareId})
      await chrome.storage.session.set({watch})
    } else if (change.status==='complete' && !watch.documentId) {
      await attach(watch)
    }
  }).catch(()=>{if(id===activeTabId) void disconnectActiveTab()})
})

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg?.target !== 'background') return false
  restored.then(()=>handle(msg,sender,sendResponse)).catch(()=>sendResponse({ok:false}))
  return true
})

function handle(msg,sender,sendResponse) {
  const watch=selection
  const fromPage = watch && sender.tab?.id===watch.tabId && watch.documentId &&
    sender.documentId===watch.documentId && msg.shareId===watch.shareId
  const fromBridge = sender.url === chrome.runtime.getURL(OFFSCREEN_URL)
  const fromPopup = sender.url === chrome.runtime.getURL('popup.html')

  if (msg.command === 'request_frame' && fromBridge && watch?.documentId && msg.shareId===watch.shareId) {
    chrome.tabs.sendMessage(watch.tabId,{command:'request_frame',videoId:msg.videoId,
      frameEpoch:msg.frameEpoch,requestId:msg.requestId,priority:msg.priority,reviewAtMs:msg.reviewAtMs},{documentId:watch.documentId}).catch(()=>{})
    sendResponse({ok:true})
    return
  }
  if (msg.wsStatus && fromBridge && msg.shareId===watch?.shareId) {
    lastWsStatus = { ...lastWsStatus, ...msg.wsStatus }
    if (watch?.documentId) {
      chrome.tabs.sendMessage(watch.tabId,{command:'vod_policy',shareId:watch.shareId,
        enabled:watch.adaptive && !!lastWsStatus.adaptiveVod},{documentId:watch.documentId}).catch(()=>{})
    }
    updateBadge()
    sendResponse({ ok: true })
    return true
  }

  if (msg.packet && fromPage) {
    if (msg.packet.type === 'media_state') {
      lastMediaState = msg.packet
      updateBadge()
    }
    toBridge('send_packet',{packet:msg.packet,shareId:watch.shareId}).catch(()=>{})
    sendResponse({ ok: true })
    return true
  }

  if (msg.tabCropFallback && fromPage && watch.cropAllowed) {
    chrome.runtime.sendMessage({
      target: 'offscreen',
      command: 'tab_crop_fallback',
      tabCropFallback: msg.tabCropFallback,shareId:watch.shareId,
    }).catch(() => {})
    sendResponse({ ok: true })
    return true
  }

  if (!fromPopup) return sendResponse({ok:false})
  if (msg.command === 'connect_current_tab') {
    void connectTab(msg)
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
      activeTabId,mode:watch?.mode,adaptive:watch?.adaptive,warning:watch?.warning,
      wsStatus: lastWsStatus,
      mediaState: lastMediaState,
    })
    return true
  }

  sendResponse({ok:false})
}
