"""Render the actual live canvas to a fixed-time 1200×1600 H.264 demonstration."""
import argparse
import base64
import json
import subprocess
from pathlib import Path

import cv2
import numpy as np
from PIL import Image
from playwright.sync_api import sync_playwright

from artwork import WORK,QA

PLAYER = r"""
async ({w,h,config,sleeves,wardrobe})=>{
 const renderer=new Mio.Actor();
 const m=Mio.blank(true);
 const canvas=document.createElement('canvas');
 const output=document.createElement('canvas');
 for (const cv of [canvas,output]) { cv.width=w;cv.height=h; }
 const ctx=output.getContext('2d');
 const ease=t=>t*t*(3-2*t);
 const curve=t=>ease(Math.min(1,Math.max(0,t)));
 const set=(outfit,expr,change)=> {
    let model=Mio.blank(true);
    Mio.preset(model,"outfits",outfit);
    Mio.preset(model,"expressions",expr);
    Object.assign(model.choice,change);
    return model;
 };
 const clips=wardrobe ? [
    set("miko","neutral",{hair:"bob",armR:"rest",armL:"rest"}),
    set("indigo","wink",{hair:"pony",armR:"hip",armL:"wave",skin:"tan",pin:"gold",glasses:"gold"}),
    set("crimson","smile",{hair:"bob",armR:"heart",armL:"heart",skin:"deep",glasses:"none",clip:"bow",pin:"none"}),
    set("gothic","blush",{hair:"long",armR:"down",armL:"hip",skin:"winter",pin:"red",earrings:"ribbon",glasses:"none"}),
    set("school","happy",{hair:"bob",armR:"peace",armL:"hip",glasses:"none",pin:"none",iris:"blue"}),
    set("street","neutral",{hair:"pony",armR:"hip",armL:"down",pin:"none",cuff:"yes",skin:"deep",clip:"cross"}),
    set("summer","smile",{hair:"bob",armR:"wave",armL:"down",glasses:"none",pin:"none",skin:"tan",earrings:"gem"}),
    set("off","neutral",{hair:"long",armR:"hip",armL:"hip",glasses:"silver"}),
 ] : sleeves ? [
    set("off","neutral",{armR:"down",armL:"hip"}),
    set("off","wink",{hair:"bob",armR:"wave",armL:"down",pin:"none",glasses:"none",earrings:"gem"}),
    set("off","smile",{hair:"pony",armR:"hip",armL:"hip",skin:"tan",pin:"gold",glasses:"gold"}),
    set("off","happy",{hair:"bob",armR:"heart",armL:"heart",glasses:"none",earrings:"sakura",pin:"none"}),
 ] : config ? [Mio.validate(config)] : [
    m,
    set("miko","neutral",{armR:"rest",armL:"rest"}),
    set("school","wink",{hair:"pony",glasses:"gold",armR:"wave",armL:"hip",tights:"black",leg:"cross",pin:"none",earrings:"sakura"}),
    set("indigo","smile",{hair:"twin",armR:"peace",armL:"hip",glasses:"none",pin:"gold",clip:"moon",leg:"up",tights:"white",skin:"winter",fx:"purple"}),
    set("crimson","happy",{hair:"hime",fringe:"straight",skin:"tan",armR:"heart",armL:"heart",pin:"red",glasses:"none",fx:"pink"}),
    set("street","jitome",{hair:"twin",skin:"deep",leg:"walk",armR:"hip",armL:"point",pin:"none",clip:"cross",glasses:"visor",cuff:"yes",halo:"tech",panels:"yes",grid:"yes",fx:"cyan",tights:"black"}),
    set("summer","surprised",{hair:"bob",armR:"wave",armL:"down",glasses:"none",earrings:"gem",pin:"none",iris:"blue",leg:"walk",tights:"white"}),
    set("gothic","sleepy",{hair:"hime",fringe:"straight",armR:"down",armL:"down",glasses:"none",earrings:"ribbon",pin:"none",clip:"moon",leg:"sit",tights:"black",skin:"winter"}),
    set("off","blush",{hair:"long",armR:"rest",armL:"hip",skin:"tan",clip:"bow",pin:"none",glasses:"gold"}),
    set("aqua","happy",{hair:"bob",armR:"heart",armL:"heart",pin:"none",clip:"moon",glasses:"none",iris:"blue",earrings:"sakura",fx:"pink"}),
    set("miko","neutral",{hair:"long",armR:"rest",armL:"rest"}),
    m
 ];
 for (const clip of clips) await renderer.ensure(clip);
 const duration=wardrobe ? 16 : config||sleeves ? 8 : 24, length=duration/clips.length;
 function draw(n,t,z,opacity) {
    const i=n%clips.length;
    const mod=clips[i];
    let framing=[2,3,5,6,7].includes(i)?"full":"portrait";
    const phase=t*2*Math.PI/8;
    let zoom=.978+.014*Math.sin(phase);
    let explode=0;
    let pan=i===10?-55:0, shift=0;
    if (wardrobe) {
      framing="bust";
      zoom=[1.095,.808,1.104,1.004,.942,1.004,.916,1.087][i]+.014*Math.sin(phase);
      // Centre the widest hand-wave envelope, including the outer fingertips.
      shift=i===1 ? -114 : i===6 ? 29 : 0;
      pan=64;
    } else if (sleeves) {
      framing="bust";
      zoom=([1.005,.956,1.107,1.107][i])+.012*Math.sin(phase);
      pan=69;
    } else if (!config) {
      if (i===1) {
        explode=.63*curve(z*3.6)*curve((1-z)*3.2);
        zoom-=.39*explode;
      }
      if (i===8) zoom=.928+.012*Math.sin(phase);
      if (i===10) framing="face";
      if (i===10) zoom=.90+.06*curve(z);
      if (i===11) zoom=.978+.014*Math.sin(phase);
    } else {framing="paper";zoom=1;}
    const ok=renderer.draw(canvas,mod,{time:t,live:true,cover:true,
        x:.54*Math.sin(phase)+.24*Math.sin(2*phase),
        y:.36*Math.cos(phase*2),explode,camera:{mode:framing,zoom,x:shift,y:pan}});
    if (!ok) throw Error("Missing artwork at "+i);
    ctx.globalAlpha=opacity;ctx.drawImage(canvas,0,0);
 }
 window.frame = i=>{
    const t=i%duration;
    const clip=Math.floor(t/length);
    const z=t/length-clip;
    ctx.globalAlpha=1;ctx.fillStyle='#172133';ctx.fillRect(0,0,w,h);
    draw(clip,t,z,1);
    if ((sleeves || wardrobe) && z>.86) draw(clip+1,t,0,curve((z-.86)/.115));
    else if (!sleeves && !wardrobe && clips.length>1 && z>.91 && clip!==clips.length-1) draw(clip+1,t,0,curve((z-.91)/.09));
    return output.toDataURL('image/jpeg',.98).split(',')[1];
 };
 return duration;
}
"""


def path_for(sleeves,wardrobe):
    return WORK/"output"/("Mio-wardrobe.mp4" if wardrobe else "Mio-sleeves.mp4" if sleeves else "Mio-demo.mp4")


def render(profile=None,target=None,fps=30,sleeves=False,wardrobe=False):
    config=json.loads(profile.read_text()) if profile else None
    if target is None:
        target=path_for(sleeves,wardrobe)
    width,height=1200,1600
    with sync_playwright() as pw:
        browser=pw.chromium.launch(channel="chrome",headless=True)
        try:
            page=browser.new_page()
            page.context.set_offline(True)
            # Use local scripts directly so no part of the dashboard or API is started.
            page.goto((WORK/"output/Mio.html").as_uri())
            page.wait_for_function("window.Mio && document.querySelector('#loader').hidden")
            page.locator("#play").click()
            seconds=page.evaluate(PLAYER,dict(w=width,h=height,config=config,sleeves=sleeves,wardrobe=wardrobe))
            cmd=["ffmpeg","-nostdin","-loglevel","error","-y","-f","image2pipe","-framerate",str(fps),
                 "-c:v","mjpeg","-i","-","-vf","scale=in_range=full:out_range=tv:in_color_matrix=bt601:out_color_matrix=bt709",
                 "-an","-c:v","libx264","-preset","fast","-crf","15","-pix_fmt","yuv420p",
                 "-color_primaries","bt709","-color_trc","bt709","-colorspace","bt709","-movflags","+faststart",str(target)]
            with subprocess.Popen(cmd,stdin=subprocess.PIPE) as pipe:
                for n in range(seconds*fps):
                    encoded=page.evaluate("(t)=>frame(t)",n/fps)
                    pipe.stdin.write(base64.b64decode(encoded))
                    if n%(fps*2)==0:
                        print(n,"/",seconds*fps,flush=True)
                pipe.stdin.close()
                if pipe.wait()!=0:
                    raise RuntimeError("ffmpeg failed")
        finally:
            browser.close()
    verify(target,seconds,fps,sleeves)


def verify(target,seconds=24,fps=30,sleeves=False):
    cap=cv2.VideoCapture(str(target))
    assert cap.isOpened() and cap.get(cv2.CAP_PROP_FPS)==fps
    sheet=Image.new("RGB",(300*4,400*((seconds+7)//8)))
    n=0
    diffs=[]
    first=None
    while True:
        ok,frame=cap.read()
        if not ok: break
        assert frame.shape==(1600,1200,3)
        if n%(fps*2)==fps:
            k=n//(fps*2)
            img=Image.fromarray(cv2.resize(frame,(300,400),interpolation=cv2.INTER_AREA)[:,:,::-1])
            sheet.paste(img,(k%4*300,k//4*400))
        small=cv2.resize(frame,(240,320),interpolation=cv2.INTER_AREA)
        if n==0: first=small
        else: diffs.append(float(cv2.absdiff(small,previous).mean()))
        n+=1
        previous=small
    cap.release()
    assert n==seconds*fps
    tail=float(cv2.absdiff(first,previous).mean())
    assert tail<max(2.5, np.percentile(diffs,95)*1.15)
    report=dict(frames=n,duration=seconds,fps=fps,loop_rgb_error=tail,median_change=float(np.median(diffs)),
                max_change=float(max(diffs)),size=target.stat().st_size)
    print(report,flush=True)
    if seconds==16:
        sheet.save(QA/"wardrobe-reel.png")
        (QA/"wardrobe-reel.json").write_text(json.dumps(report,indent=2)+"\n")
    elif sleeves:
        sheet.save(QA/"sleeve-reel.png")
        (QA/"sleeve-reel.json").write_text(json.dumps(report,indent=2)+"\n")
    elif seconds==24:
        sheet.save(QA/"showcase.png")
        (QA/"demo.json").write_text(json.dumps(report,indent=2)+"\n")


if __name__=="__main__":
    args=argparse.ArgumentParser(description=__doc__)
    kind=args.add_mutually_exclusive_group()
    kind.add_argument("--look",type=Path)
    kind.add_argument("--sleeves",action="store_true")
    kind.add_argument("--wardrobe",action="store_true")
    args.add_argument("--output",type=Path)
    args.add_argument("--verify",action="store_true")
    opts=args.parse_args()
    if opts.look and not opts.output:
        args.error("--look requires a separate --output destination")
    if opts.verify:
        path=path_for(opts.sleeves,opts.wardrobe)
        verify(opts.output or path,16 if opts.wardrobe else 8 if opts.look or opts.sleeves else 24,sleeves=opts.sleeves)
    else:
        render(opts.look,opts.output,sleeves=opts.sleeves,wardrobe=opts.wardrobe)
