/* Export a chosen combination as a flat stack of positioned, editable RGBA layers.
   No external codec, network upload, or browser filesystem permission is needed. */
(() => {
  "use strict";
  const bytes=(...values)=>new Uint8Array(values);
  const u16=n=>bytes(n>>>8,n);
  const u32=n=>bytes(n>>>24,n>>>16,n>>>8,n);
  const ascii=s=>new TextEncoder().encode(s);
  const zeros=n=>new Uint8Array(n);
  const length=items=>items.reduce((n,x)=>n+x.byteLength,0);
  function nameTags(p) {
    const token=ascii(p.id);
    const label=p.id+"  "+p.label;
    const unicode=new Uint8Array(4+label.length*2);
    const view=new DataView(unicode.buffer);
    view.setUint32(0,label.length);
    for (let i=0;i<label.length;i++) view.setUint16(4+i*2,label.charCodeAt(i));
    const pad=(4-unicode.length%4)%4;
    return [zeros(8),bytes(token.length),token,zeros((3-token.length%4+4)%4),
      ascii("8BIMluni"),u32(unicode.length+pad),unicode,zeros(pad)];
  }
  function planes(rgba,matte=false) {
    const n=rgba.length/4, r=zeros(n),g=zeros(n),b=zeros(n),a=zeros(n);
    for (let i=0,j=0;i<n;i++,j+=4) {
      const alpha=rgba[j+3];
      a[i]=alpha;
      if (matte) {
        // PSD's composite stores RGB matted on white and a separate coverage channel.
        const f=alpha/255;
        r[i]=Math.round(255+(rgba[j]-255)*f);
        g[i]=Math.round(255+(rgba[j+1]-255)*f);
        b[i]=Math.round(255+(rgba[j+2]-255)*f);
      } else {
        r[i]=rgba[j];g[i]=rgba[j+1];b[i]=rgba[j+2];
      }
    }
    return [r,g,b,a];
  }
  function extent(layer) {
    const {p,matrix}=layer;
    const corners=[[0,0],[0,p.h],[p.w,0],[p.w,p.h]].map(([x,y])=>Mio.project(matrix,p.x+x,p.y+y));
    const xs=corners.map(v=>v[0]),ys=corners.map(v=>v[1]);
    return [Math.floor(Math.min(...xs)),Math.floor(Math.min(...ys)),Math.ceil(Math.max(...xs)),Math.ceil(Math.max(...ys))];
  }
  async function savePSD(actor,model,stage,progress) {
    await actor.ensure(model);
    const {width,height}=Mio.data;
    const preview=document.createElement("canvas"),temp=document.createElement("canvas");
    preview.width=width;preview.height=height;
    const merged=preview.getContext("2d",{willReadFrequently:true});
    const layers=actor.frame(model,{live:false}).layers.filter(l=>l.opacity>0 && (stage || l.p.bone!=="stage"));
    if (!layers.length) throw new Error("表示するパーツを選んでください");
    const records=[],pixels=[];
    const ctx=temp.getContext("2d",{willReadFrequently:true});
    for (const [i,layer] of layers.entries()) {
      const [left,top,right,bottom]=extent(layer);
      const w=right-left,h=bottom-top;
      if (!(w>0 && h>0)) throw new Error("レイヤーの範囲を取得できませんでした");
      if (w*h>24000000) throw new Error("拡大したレイヤーが大きすぎます。倍率を下げてください");
      temp.width=w;temp.height=h;
      ctx.imageSmoothingQuality="high";
      actor.paint(ctx,layer,[1,0,0,1,-left,-top]);
      merged.drawImage(temp,left,top);
      const extra=nameTags(layer.p);
      records.push(u32(top),u32(left),u32(bottom),u32(right),u16(4));
      for (const channel of [0,1,2,-1]) records.push(u16(channel),u32(2+w*h));
      records.push(ascii("8BIMnorm"),bytes(255,0,0,0),u32(length(extra)),...extra);
      for (const plane of planes(ctx.getImageData(0,0,w,h).data)) pixels.push(u16(0),plane);
      if (progress && i%12===0) {
        progress(Math.round(i/layers.length*95));
        await new Promise(resolve=>setTimeout(resolve,0));
      }
    }
    const stack=[u16(-layers.length),...records,...pixels];
    if (length(stack)%2) stack.push(bytes(0));
    const masks=[u32(length(stack)),...stack,u32(0)];
    const header=[ascii("8BPS"),u16(1),zeros(6),u16(4),u32(height),u32(width),u16(8),u16(3),
      u32(0),u32(0),u32(length(masks))];
    const composite=planes(merged.getImageData(0,0,width,height).data,true);
    progress?.(100);
    return new Blob([...header,...masks,u16(0),...composite],{type:"image/vnd.adobe.photoshop"});
  }
  Mio.savePSD=savePSD;
})();
