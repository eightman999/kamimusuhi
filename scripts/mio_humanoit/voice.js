// Sound never leaves this tab. Humanoit's UHV1 motion sampler is driven by
// an explicitly local energy / zero-crossing estimate, not a speech model.
import {readVoice,voiceFps,voiceRate,waveform} from "./humanoit/src/motion/voice.js";
import {clamp} from "./mesh.js";
export const channels=["jawOpen","mouthFunnel"];
const frameSize=voiceRate/voiceFps;

export function analyze(samples) {
  if(!(samples instanceof Float32Array)||samples.length<frameSize||samples.length>voiceRate*60)
    throw Error("音声は0.02秒から60秒までです");
  waveform(samples); // Also reject silence and non-finite peaks.
  const steps=Math.floor(samples.length/frameSize), energy=[], fricated=[];
  for(let i=0;i<steps;i++) {
    let sum=0,crossings=0;
    for(let j=0;j<frameSize;j++){
      const k=i*frameSize+j, v=samples[k];
      if(!Number.isFinite(v))throw Error("音声を確認してください");
      sum+=v*v;
      if(j>0 && (v>0)!==(samples[k-1]>0))crossings++;
    }
    energy.push(Math.sqrt(sum/frameSize));
    fricated.push(clamp(crossings/44));
  }
  const sorted=energy.slice().sort((a,b)=>a-b);
  const ceiling=Math.max(.0001,sorted[Math.floor(.96*steps)],sorted.at(-1)*.22);
  const names=new TextEncoder().encode(JSON.stringify(channels)), offset=16+names.length;
  const data=new Uint8Array(offset+4*steps), view=new DataView(data.buffer);
  view.setUint32(0,0x55485631);view.setUint32(4,samples.length,true);
  view.setUint32(8,names.length,true);view.setUint32(12,2,true);data.set(names,16);
  let open=0;
  for(let i=0;i<steps;i++) {
    const target=clamp((energy[i]/ceiling-.047)*1.18)**.66*(1-.41*fricated[i]);
    open+=(target-open)*(target>open?.84:.65);
    view.setUint16(offset+4*i,Math.round(65535*open),true);
    view.setUint16(offset+4*i+2,Math.round(65535*(1-fricated[i])*.56*open),true);
  }
  const track=readVoice(data,channels);
  return {sample:track.sampler(),length:track.length,data};
}

export function voicePlayer(notice) {
  // A resize can request a redraw even while paused. Keep the last pose
  // synchronized with the frozen audio clock until the next live frame.
  let lastSample=null;
  let generation=0,context,source,track,started=0,active=false,speech=null,paused=false,pausedAt=0;
  async function interrupt() {
    generation++;lastSample=null;
    if(speech) {
      speech.onend=speech.onerror=null;
      speechSynthesis.cancel();
      if(paused)speechSynthesis.resume();
      speech=null;
    }
    if(source) {
      source.onended=null;
      source.stop();
      source.disconnect();
    }
    const old=context;
    source=track=context=null;
    paused=active=false;
    if(old && old.state!=="closed")await old.close().catch(()=>{});
  }
  function stop() {
    interrupt();
    notice("");
  }
  async function play(file) {
    stop();
    if(!file||file.size>12*1024*1024)throw Error("12 MB以内のPCM WAVを選んでください");
    const token=generation;
    const audio=context=new AudioContext({sampleRate:voiceRate});
    try {
      await audio.resume();
      const input=await file.arrayBuffer();
      if(generation!==token)return;
      const v=new DataView(input);
      // Limit the decoded size before handing anything to an audio codec.
      if(v.byteLength<44||v.getUint32(0)!==0x52494646||v.getUint32(8)!==0x57415645||
        v.getUint32(12)!==0x666d7420||v.getUint16(20,true)!==1||
        ![1,2].includes(v.getUint16(22,true))||v.getUint32(24,true)<8000||
        v.getUint32(24,true)>96000||![8,16,24,32].includes(v.getUint16(34,true)))
        throw Error("PCM WAVの音声が必要です");
      const buffer=await audio.decodeAudioData(input);
      if(generation!==token)return;
      const mono=new Float32Array(buffer.length);
      for(let i=0;i<buffer.numberOfChannels;i++) {
        const a=buffer.getChannelData(i);
        for(let k=0;k<a.length;k++)mono[k]+=a[k]/buffer.numberOfChannels;
      }
      const samples=buffer.sampleRate===voiceRate?mono:Float32Array.from(
        {length:Math.round(buffer.duration*voiceRate)},(_,k)=>mono[Math.floor(k*buffer.sampleRate/voiceRate)]);
      track=analyze(samples);
      source=audio.createBufferSource();
      source.buffer=buffer;
      source.connect(audio.destination);
      source.onended=()=>{if(generation===token)stop();};
      started=audio.currentTime;
      source.start(started);
      active=true;notice("WAV · 端末内で再生中");
      if(paused)await audio.suspend();
    }catch(e){
      if(generation!==token)return;
      stop();
      throw e;
    }
  }
  function speak(text) {
    stop();
    const local=window.speechSynthesis?.getVoices().find(v=>v.localService && /^ja(?:-|$)/i.test(v.lang));
    if(!local || speechSynthesis.speaking || speechSynthesis.pending || speechSynthesis.paused) {
      notice("端末内の日本語音声を利用できません");
      return;
    }
    speech=new SpeechSynthesisUtterance(text.slice(0,300));
    speech.lang=local.lang;speech.voice=local;
    speech.onend=stop;
    speech.onerror=()=>{stop();notice("読み上げを中止しました");};
    speech.onboundary=e=>{started=performance.now()*.001-e.charIndex*.105;};
    started=performance.now()*.001;
    active=true;notice("日本語 · 端末内で読み上げ中");
    speechSynthesis.speak(speech);
  }
  function sample() {
    if(!active)return null;
    if(paused)return lastSample;
    if(track) {
      const time=context.currentTime-started;
      const {raw}=track.sample(time);
      lastSample={open:raw[0],round:raw[1],seconds:time,mode:"WAV"};
      return lastSample;
    }
    const time=performance.now()*.001-started;
    lastSample={...kana(speech.text,time),seconds:time,mode:"speech"};
    return lastSample;
  }
  function suspend(value) {
    if(value===paused)return;
    paused=value;
    if(context)(value?context.suspend():context.resume()).catch(()=>{});
    if(speech){
      if(value) {pausedAt=performance.now()*.001;speechSynthesis.pause();}
      else {started+=performance.now()*.001-pausedAt;speechSynthesis.resume();}
    }
  }
  return {play,speak,sample,stop,suspend,get active(){return active;},get reading(){return !!speech;}};
}

// Silent gestures use text timing. Do not present these as synchronized audio.
export function kana(text,seconds) {
  const index=seconds/.105, c=text[Math.floor(index)]||"";
  if(!c||/[\s、。？！…!?,.んっンッ]/.test(c))return {open:0,round:0};
  const round=/[おこそとのほもよろをうくすつぬふむゆるオウゥォ]/.test(c)?.74:.07;
  const gain=/[いきしちにひみりイィ]/.test(c)?.34:.71;
  return {open:gain*(.19+.81*Math.sin((index%1)*Math.PI)),round};
}
