import test from 'node:test'
import assert from 'node:assert/strict'
import vm from 'node:vm'
import {readFileSync} from 'node:fs'

// Exercise the extension's real listeners. Chrome dispatches close after close() returns.
function offscreen(extra={}) {
  const sockets=[],timeouts=new Map(),events=[],intervals=new Map()
  let receive
  class Socket {
    static OPEN=1
    constructor(){sockets.push(this);this.handlers={};this.sent=[]}
    addEventListener(name, fn){this.handlers[name]=fn}
    send(data){this.sent.push(JSON.parse(data))}
    close(){this.readyState=2}
    message(data){this.handlers.message({data:JSON.stringify(data)})}
    accept(){this.readyState=1;this.handlers.open();this.message({type:'hello_ack',ok:true})}
  }
  const chrome={runtime:{onMessage:{addListener(fn){receive=fn}},
    async sendMessage(msg){events.push(msg)}}}
  vm.runInNewContext(readFileSync(new URL('../extension/offscreen.js',import.meta.url),'utf8'),{
    ...extra,chrome,WebSocket:Socket,document:{createElement:()=>({getContext:()=>({})})},
    setTimeout(fn,delay){timeouts.set(fn,delay);return fn},clearTimeout(id){timeouts.delete(id)},
    setInterval(fn,delay){intervals.set(fn,delay);return fn},clearInterval(id){intervals.delete(id)},
  })
  const send=(command,data)=>{
    let result
    receive({target:'offscreen',command,...data},{},reply=>{result=reply})
    return result
  }
  function connect(){send('connect',{token:'test'});const s=sockets.at(-1);s.accept();return s}
  return {connect,send,sockets,timeouts,intervals,events}
}

test('late events on the replaced socket cannot disconnect or restart its replacement',()=>{
  const env=offscreen()
  const first=env.connect()
  const second=env.connect()
  first.handlers.close()
  assert.equal(env.timeouts.size,0,'stale close must not schedule a reconnect')
  first.handlers.error()
  first.message({type:'disconnect',reason:'replaced_by_new_connection'})
  assert.equal(env.events.at(-1).wsStatus.connected,true)
  env.send('send_packet',{packet:{type:'media_state',positionMs:3250}})
  assert.equal(second.sent.at(-1).positionMs,3250)
  assert.equal(second.readyState,1)
})

test('a real transport loss retries once and an explicit disconnect cancels retries',()=>{
  const env=offscreen()
  const socket=env.connect()
  socket.handlers.close()
  assert.deepEqual([...env.timeouts.values()],[1000])
  const retry=[...env.timeouts.keys()][0]
  retry()
  assert.equal(env.sockets.length,2)
  const next=env.sockets[1]
  next.accept()
  env.send('disconnect')
  next.handlers.close()
  assert.equal(env.timeouts.size,0)
  assert.equal(env.events.at(-1).wsStatus.connected,false)
})

test('DOM delta transport keeps player clock, explicit clears and full snapshot on reconnect',()=>{
  const env=offscreen(),s=env.connect()
  const packet={type:'media_state',frameEpoch:1,videoId:'demo',title:'lecture',channel:'T',chapter:'intro',positionMs:0}
  const send=extra=>env.send('send_packet',{packet:{...packet,...extra}})
  s.message({type:'hello_ack',ok:true,domPatch:true})
  send({})
  assert.equal(s.sent.at(-1).title,'lecture')
  send({positionMs:3010})
  assert.equal(s.sent.at(-1).positionMs,3010)
  for(const k of ['title','channel','chapter'])assert.equal(k in s.sent.at(-1),false)
  send({chapter:''})
  assert.equal(s.sent.at(-1).chapter,'')
  s.handlers.close()
  ;[...env.timeouts.keys()][0]()
  const second=env.sockets.at(-1)
  second.readyState=1
  second.handlers.open()
  second.message({type:'hello_ack',ok:true,domPatch:true})
  assert.equal(second.sent.at(-1).title,'lecture')
  assert.equal(second.sent.at(-1).chapter,'')
  send({frameEpoch:2})
  assert.equal(second.sent.at(-1).channel,'T')
})

test('a silent handshake or a missing pong reconnects only the socket that failed',()=>{
  const env=offscreen()
  env.send('connect',{token:'test'})
  const first=env.sockets[0]
  first.readyState=1
  first.handlers.open()
  const fire=delay=>{
    const fn=[...env.timeouts.keys()].find(f=>env.timeouts.get(f)===delay)
    assert.ok(fn)
    env.timeouts.delete(fn)
    fn()
  }
  fire(6500)
  assert.equal(env.send('get_status').phase,'retrying')
  fire(1000)
  const next=env.sockets[1]
  next.accept()
  first.handlers.close()
  assert.equal(env.send('get_status').connected,true)
  const ping=[...env.intervals.keys()][0]
  for(let i=0;i<3;i++){
    ping()
    assert.equal(next.sent.at(-1).type,'ping')
    next.message({type:'pong'})
  }
  assert.equal(env.timeouts.size,0)
  ping()
  ping()
  assert.equal(env.intervals.size,0)
  assert.equal(env.send('get_status').phase,'retrying')
  assert.equal(env.timeouts.size,1)
  env.send('disconnect')
  assert.equal(env.timeouts.size,0)
})

test('invalid tokens stop retries and retain a safe reason, never a token or prior page',()=>{
  const env=offscreen(),socket=env.connect()
  env.send('send_packet',{packet:{type:'media_state',title:'private',videoId:'media',frameEpoch:1}})
  socket.message({type:'error',code:'unauthorized'})
  socket.handlers.close()
  const s=env.send('get_status')
  assert.equal(s.connected,false)
  assert.ok(s.error.includes('토큰'))
  assert.equal(s.phase,'stopped')
  assert.equal(env.timeouts.size,0)
  env.send('disconnect')
  assert.equal(env.send('get_status').mediaState,null)
  assert.equal(env.send('get_status').error,'')
})

test('status counts actual deliveries and rejects stale captions, unrelated shares and queued images',()=>{
  const env=offscreen()
  env.send('connect',{token:'test',shareId:'a'})
  const socket=env.sockets[0]
  socket.accept()
  const send=packet=>env.send('send_packet',{shareId:'a',packet:{videoId:'x',frameEpoch:2,...packet}}).ok
  assert.ok(send({type:'media_state',isLive:true,playerReady:true}))
  assert.equal(send({type:'caption_or_chat',frameEpoch:1}),false)
  assert.ok(send({type:'caption_or_chat',kind:'caption'}))
  assert.ok(send({type:'video_frame'}))
  socket.bufferedAmount=700000
  assert.equal(send({type:'video_frame'}),false)
  env.send('disconnect',{shareId:'other'})
  const s=env.send('get_status',{shareId:'a'})
  assert.equal(s.connected,true)
  assert.equal(s.sent.frames,1)
  assert.equal(s.sent.captions,1)
  assert.equal(s.sent.backpressure,1)
  assert.equal(s.mediaState.videoId,'x')
  assert.equal(env.send('get_status',{shareId:'other'}).ok,false)
})

test('a stopped audio track is reported even when the socket is still connected',async()=>{
  const handlers={}
  let stops=0
  const track={kind:'audio',readyState:'live',addEventListener:(key,fn)=>{handlers[key]=fn},stop(){stops++}}
  const stream={getTracks:()=>[track],getVideoTracks:()=>[],getAudioTracks:()=>[track]}
  class AudioContext {
    state='running'
    createMediaStreamSource(){return {connect(){}}}
    createGain(){return {gain:{value:1},connect(){}}}
    createScriptProcessor(){return {connect(){},disconnect(){}}}
    async close(){}
  }
  const env=offscreen({navigator:{mediaDevices:{async getUserMedia(){return stream}}},AudioContext})
  env.send('connect',{token:'test',streamId:'fixture',audioAllowed:true})
  env.sockets[0].accept()
  await new Promise(setImmediate)
  assert.ok(env.send('get_status').hasAudio)
  track.readyState='ended'
  handlers.ended()
  const state=env.send('get_status')
  assert.equal(state.hasAudio,false)
  assert.ok(state.captureWarning.includes('오디오'))
  assert.equal(state.connected,true)
  env.send('disconnect')
  assert.equal(stops,1)
  assert.equal(env.send('get_status').captureWarning,'')
})

test('an old tab acquisition failure cannot overwrite a newer connection',async()=>{
  let rejectOld
  const env=offscreen({navigator:{mediaDevices:{getUserMedia(){return new Promise((_,reject)=>{rejectOld=reject})}}}})
  env.send('connect',{token:'first',streamId:'slow',audioAllowed:true})
  env.sockets[0].accept()
  env.connect()
  rejectOld(Error('late rejection'))
  await new Promise(setImmediate)
  const status=env.send('get_status')
  assert.equal(status.connected,true)
  assert.equal(status.captureWarning,'')
  assert.equal(status.error,'')
})
