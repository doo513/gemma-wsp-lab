'use strict'

/**
 * AIRI Companion Bridge — MV3 Background Service Worker
 * Coordinates active watched tab <-> persistent Offscreen Document WebSocket <-> Action Badge.
 */

const OFFSCREEN_URL = 'offscreen.html'

class BridgeError extends Error {}
async function attempt(operation,notice){
  try{return await operation()}
  catch(error){
    if(error instanceof BridgeError)throw error
    throw new BridgeError(notice)
  }
}

let activeTabId = null
let selection = null
const restored = chrome.storage.session.get('watch').then(({watch})=>{
  selection = watch || null
  activeTabId = selection?.tabId ?? null
}).catch(()=>{attachError='이전 공유 정보를 복원하지 못했습니다. 현재 탭에서 다시 연결해 주세요.'})
const toBridge = (command,fields={}) => chrome.runtime.sendMessage({target:'offscreen',command,...fields})
const files = ['media-source.js','frame-provider.js','content.js']
// Serialize only ownership changes. Never put high frequency data behind
// a capture request, or hold a queue of images while a page is loading.
let transition=restored
let attachError=''
function changeOwner(task) {
  const result=transition.then(task)
  transition=result.catch(()=>{})
  return result
}
function originOf(tab){
  try {return new URL(tab?.url).origin} catch {return null}
}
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
  const old=selection
  selection=null
  activeTabId=null
  lastMediaState=null
  lastWsStatus={connected:false,audioCaptureEnabled:false,hasTabStream:false,error:''}
  updateBadge()
  // Release the old capture before requesting a replacement for this tab.
  const stop=old?.documentId ? chrome.tabs.sendMessage(old.tabId,
    {command:'stop_capture',shareId:old.shareId},{documentId:old.documentId}).catch(()=>{}) : null
  await Promise.all([stop,chrome.storage.session.remove('watch'),
    toBridge('disconnect',{shareId:old?.shareId}).catch(()=>{})])
}

async function statusFor(watch) {
  const state=await toBridge('get_status',{shareId:watch.shareId}).catch(()=>null)
  if(selection!==watch || !state || state.ok===false)return null
  const {mediaState,...wsState}=state
  lastWsStatus={...lastWsStatus,...wsState}
  if(mediaState && watch.documentId)lastMediaState=mediaState
  return state
}

async function getPopupState() {
  const watch=selection
  if(watch){
    const state=await statusFor(watch)
    if(selection===watch && !state)lastWsStatus={connected:false,error:'브리지에 응답이 없습니다. 현재 탭에서 다시 연결해 주세요.'}
  }
  return {activeTabId,mode:selection?.mode,adaptive:selection?.adaptive,warning:selection?.warning,
    wsStatus:attachError ? {...lastWsStatus,error:attachError} : lastWsStatus,mediaState:lastMediaState}
}

async function attach(watch) {
  const tab = await chrome.tabs.get(watch.tabId)
  if (selection !== watch || originOf(tab) !== watch.origin) throw new BridgeError('공유할 탭이 바뀌었습니다.')
  const target = {tabId:watch.tabId,frameIds:[0]}
  const [doc] = await chrome.scripting.executeScript({target,files})
  if (!doc?.documentId || selection !== watch) throw new BridgeError('영상 페이지에 접근할 수 없습니다.')
  watch.documentId = doc.documentId
  await chrome.storage.session.set({watch})
  if (selection !== watch) return
  // MV3 can suspend the service worker between navigations. The active
  // offscreen page owns the authenticated capabilities, not the worker cache.
  const policy=await statusFor(watch)
  if(selection!==watch)return
  if(!policy)throw new BridgeError('브리지 준비가 완료되지 않았습니다.')
  if(policy.phase==='stopped' && policy.error)return
  const res = await chrome.tabs.sendMessage(watch.tabId,{command:'start_capture',shareId:watch.shareId,
    adaptiveVod:watch.adaptive && lastWsStatus.adaptiveVod===true,liveChat:lastWsStatus.liveChat===true,
    mode:watch.mode,cropAllowed:watch.cropAllowed,binary:watch.binary},{documentId:watch.documentId})
  if (!res?.ok) throw new BridgeError('영상 입력을 시작하지 못했습니다.')
  if (selection === watch) {
    lastMediaState = res.state
    updateBadge()
  }
}

async function connectTab({tabId,token,mode,vodPolicy,cropAllowed,audioAllowed}) {
  const tab=await chrome.tabs.get(tabId)
  if(!tab.active || !/^https?:\/\//i.test(tab.url||''))throw new BridgeError('활성 웹 탭을 선택해 주세요.')
  if(typeof token!=='string' || !token.trim())throw new BridgeError('AIRI 설정에서 브리지 토큰을 복사해 주세요.')
  attachError=''
  if(selection)await disconnectActiveTab()
  await attempt(ensureOffscreenDocument,'브리지 백그라운드 문서를 열 수 없습니다. 확장을 새로고침해 주세요.')
  const probe=await attempt(()=>toBridge('probe_binary',{test:new Uint8Array([42]).buffer}),'브리지 문서가 응답하지 않습니다. 확장을 새로고침해 주세요.')
  const watch={tabId,origin:originOf(tab),shareId:crypto.randomUUID(),adaptive:vodPolicy==='adaptive',
    mode:['live','vod'].includes(mode)?mode:'auto',binary:probe?.ok===true,
    cropAllowed:false,warning:''}
  // Only a user-initiated popup action can reach this branch. Chrome 116+
  // supports passing an ID from the worker to the offscreen document.
  let streamId=null
  if(audioAllowed || cropAllowed) {
    try {
      streamId=await chrome.tabCapture.getMediaStreamId({targetTabId:tabId})
    }catch{}
    if(!streamId)watch.warning='탭 캡처 권한을 받지 못했습니다. 직접 읽을 수 있는 화면과 자막만 사용합니다.'
  }
  watch.cropAllowed=!!(cropAllowed && streamId)
  activeTabId=tabId
  selection=watch
  try {
    const opened=await toBridge('connect',{token,streamId,bridgeVersion:chrome.runtime.getManifest().version,
      shareId:watch.shareId,adaptiveVod:watch.adaptive,audioAllowed:!!audioAllowed,cropAllowed:watch.cropAllowed})
    if(!opened?.ok)throw new BridgeError('브리지 시작 실패')
    await attempt(()=>attach(watch),'탭에 연결할 수 없습니다. 영상 페이지를 새로고침하고 다시 시도해 주세요.')
    return {ok:true,tabId}
  } catch (err) {
    if(selection===watch)await disconnectActiveTab()
    throw err
  }
}

chrome.tabs.onRemoved.addListener(id=>{
  void changeOwner(async()=>{if(id===activeTabId)await disconnectActiveTab()})
})

chrome.tabs.onUpdated.addListener((id,change,tab)=>{
  if(!change.status && !change.url)return
  // A delayed event from a different share cannot tear down its successor.
  const owner=selection
  void changeOwner(async()=>{
    const watch=selection
    if(!watch || id!==watch.tabId || (owner && owner!==watch))return
    try {
      if(tab.url && originOf(tab)!==watch.origin)return await disconnectActiveTab()
      if(change.status==='loading' && watch.documentId) {
        watch.documentId=null
        lastMediaState=null
        await toBridge('suspend',{shareId:watch.shareId})
        await chrome.storage.session.set({watch})
      } else if(change.status==='complete' && !watch.documentId) {
        await attach(watch)
      }
    } catch {
      if(selection===watch){
        await disconnectActiveTab()
        attachError='탭 이동 후 영상에 접근할 수 없습니다. 대상 탭에서 다시 연결해 주세요.'
      }
    }
  })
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
    chrome.tabs.sendMessage(watch.tabId,{command:'request_frame',shareId:watch.shareId,videoId:msg.videoId,
      frameEpoch:msg.frameEpoch,requestId:msg.requestId,priority:msg.priority,reviewAtMs:msg.reviewAtMs},{documentId:watch.documentId}).catch(()=>{})
    sendResponse({ok:true})
    return
  }
  if (msg.wsStatus && fromBridge && msg.shareId===watch?.shareId) {
    lastWsStatus = { ...lastWsStatus, ...msg.wsStatus }
    if (watch?.documentId) {
      const command=lastWsStatus.phase==='stopped' && lastWsStatus.error?'stop_capture':'vod_policy'
      chrome.tabs.sendMessage(watch.tabId,{command,shareId:watch.shareId,
        enabled:watch.adaptive && !!lastWsStatus.adaptiveVod,liveChat:lastWsStatus.liveChat===true},{documentId:watch.documentId}).catch(()=>{})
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
    if(msg.packet.type==='live_chat'){
      toBridge('send_packet',{packet:msg.packet,shareId:watch.shareId}).then(
        ack=>sendResponse({ok:ack?.ok===true}),()=>sendResponse({ok:false}))
      return true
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
    void changeOwner(()=>connectTab(msg))
      .then(res => sendResponse(res))
      .catch(err=>sendResponse({ok:false,error:err instanceof BridgeError?err.message:'활성 영상 탭과 브리지 상태를 확인한 후 다시 연결해 주세요.'}))
    return true
  }

  if (msg.command === 'disconnect') {
    void changeOwner(async()=>{attachError='';await disconnectActiveTab()})
      .then(() => sendResponse({ ok: true }))
      .catch(()=>sendResponse({ok:false,error:'연결 상태를 초기화하지 못했습니다. 확장을 새로고침해 주세요.'}))
    return true
  }

  if (msg.command === 'get_popup_state') {
    void getPopupState().then(sendResponse,()=>sendResponse({ok:false}))
    return true
  }

  sendResponse({ok:false})
}
