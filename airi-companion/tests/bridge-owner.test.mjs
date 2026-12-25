import test from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import vm from 'node:vm'

const script=readFileSync(new URL('../extension/background.js',import.meta.url),'utf8')
function worker(restored=null){
  let watch=restored,listener,update,created=!!watch,held=false,deny=false
  let socket=watch?.shareId
  const log=[]
  const getURL=p=>'chrome-extension://fixture/'+p
  const tab={active:true,url:'https://www.youtube.com/watch?v=player'}
  const chrome={
    storage:{session:{
      async get(){return {watch}},
      async set(o){watch=structuredClone(o.watch)},
      async remove(){watch=null}
    }},
    runtime:{
      getURL,getManifest:()=>({version:'0.5.0'}),
      getContexts:async()=>created?[{}]:[],
      onMessage:{addListener(fn){listener=fn}},
      async sendMessage(m){
        log.push(m.command)
        if(m.command==='probe_binary')return {ok:true}
        if(m.command==='connect'){
          assert.equal(!!m.streamId,held)
          socket=m.shareId
          return {ok:true}
        }
        if(m.command==='disconnect'){held=false;socket=null;return {ok:true}}
        assert.equal(m.shareId,socket)
        if(m.command==='get_status')return {connected:true,hasAudio:held,adaptiveVod:true,liveChat:true,
          mediaState:{title:'current',playerReady:true,isLive:true}}
        return {ok:true}
      }
    },
    tabCapture:{async getMediaStreamId({targetTabId}){
      log.push('acquire')
      assert.equal(targetTabId,7)
      if(held || deny)throw Error('capture denied')
      held=true
      return 'one-use'
    }},
    action:{setBadgeText(){},setBadgeBackgroundColor(){}},
    offscreen:{async createDocument(){assert.ok(!created);created=true;log.push('create')}},
    tabs:{
      get:async()=>tab,
      onRemoved:{addListener(){}},
      onUpdated:{addListener(fn){update=fn}},
      async sendMessage(id,m,options){
        log.push(m.command)
        if(m.command==='start_capture'){
          assert.equal(m.shareId,socket)
          assert.equal(m.liveChat,true)
          assert.equal(options.documentId,'current')
        }
        return {ok:true,state:{playerReady:true}}
      }
    },
    scripting:{executeScript:async()=>[{documentId:'current'}]}
  }
  vm.runInNewContext(script,{chrome,URL,crypto,structuredClone,setTimeout})
  const send=(cmd,extra={},sender={url:getURL('popup.html')})=>new Promise(resolve=>
    listener({target:'background',command:cmd,...extra},sender,resolve))
  const connect=()=>send('connect_current_tab',{token:'fixture',tabId:7,audioAllowed:true,vodPolicy:'adaptive'})
  return {log,send,connect,deny:()=>{deny=true},getWatch:()=>watch,nav:(status,url=tab.url)=>update(7,{status},{url})}
}

test('two concurrent connection clicks create only one offscreen page and release the first capture',async()=>{
  const w=worker()
  const results=await Promise.all([w.connect(),w.connect()])
  assert.ok(results.every(r=>r.ok))
  assert.deepEqual(w.log.filter(x=>['create','acquire','disconnect'].includes(x)),
    ['create','acquire','disconnect','acquire'])
  const st=await w.send('get_popup_state')
  assert.equal(st.wsStatus.hasAudio,true)
  assert.equal(st.warning,'')
  assert.equal(JSON.stringify(w.getWatch()).includes('one-use'),false)
  assert.equal(JSON.stringify(w.getWatch()).includes('fixture'),false)
})

test('a restarted worker reconstructs status and accepts packets only from the selected document',async()=>{
  const w=worker({tabId:7,documentId:'current',origin:'https://www.youtube.com',shareId:'a',adaptive:true})
  const status=await w.send('get_popup_state')
  assert.equal(status.wsStatus.connected,true)
  assert.equal(status.mediaState.title,'current')
  const packet={type:'live_chat',lines:[]}
  for(const id of ['old','current']){
    const res=await w.send(null,{shareId:'a',packet},{tab:{id:7},documentId:id})
    assert.equal(res.ok,id==='current')
  }
  assert.equal(w.log.filter(x=>x==='send_packet').length,1)
})

test('same-origin refresh reattaches once and crossing the origin releases everything',async()=>{
  const w=worker()
  await w.connect()
  w.nav('loading')
  w.nav('complete')
  w.nav('complete')
  await new Promise(setImmediate)
  assert.equal(w.log.filter(x=>x==='start_capture').length,2)
  assert.equal(w.log.filter(x=>x==='suspend').length,1)
  w.nav('loading','https://example.com/')
  await new Promise(setImmediate)
  assert.equal(w.getWatch(),null)
  assert.equal((await w.send('get_popup_state')).activeTabId,null)
})

test('permission failure remains visible without dropping the direct media connection',async()=>{
  const w=worker()
  w.deny()
  assert.ok((await w.connect()).ok)
  const status=await w.send('get_popup_state')
  assert.equal(status.wsStatus.hasAudio,false)
  assert.ok(status.wsStatus.connected && status.warning)
})
