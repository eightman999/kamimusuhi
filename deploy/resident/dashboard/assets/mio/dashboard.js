/* Bind the studio model to resident expressions without changing any saved artwork. */
(() => {
  "use strict";
  window.attachMioStudio = function attachMioStudio(stage,state,rig) {
    const get=id=>document.getElementById(id);
    const canvas=get("hMioPuppetCanvas"), dialog=get("hMioStudio"), opener=get("hMioEditBtn");
    const classic=get("hMioClassicBtn"), idle=get("hMioIdleBtn"), wardrobe=get("hMioWardrobeBtn");
    const reduced=matchMedia("(prefers-reduced-motion: reduce)");
    const detail=get("hMioStageMode"), layers=get("hMioLayersBtn");
    const storage="km.mioModel";
    let actor,model,frame,paused=false,failed=false,last=0,dirty=true;
    let legacy=false,wide=false,portrait=false;
    function showPortrait() {
      document.body.classList.toggle("mio-custom-portrait",portrait && !legacy);
    }
    // Set both icon states from the saved pose. New conversation badges inherit
    // the same images, with no extra asset requests or localStorage PNG copies.
    function makePortrait(saved) {
      actor.ensure(saved).then(()=>{
        if (saved!==model) return;
        const thumb=document.createElement("canvas"), still=new Mio.Actor();
        still.images=actor.images;
        thumb.width=thumb.height=256;
        const options={camera:{mode:"face",zoom:1.05},noStage:true,live:false};
        const choice={...saved.choice};
        const urls=[];
        for (const pose of ["base","blink"]) {
          if (pose==="blink" && saved.motion.blink) {
            for (const eye of ["eyeR","eyeL"])
              if (!["wink","happy","closed"].includes(choice[eye])) choice[eye]="closed";
          }
          if (!still.draw(thumb,{...saved,choice},options)) return;
          urls.push(thumb.toDataURL());
        }
        // Keep a recognizable fallback even if the user hides or displaces the whole figure.
        const data=thumb.getContext("2d").getImageData(0,0,256,256).data;
        let solid=0;
        for (let i=3;i<data.length;i+=4) if (data[i]>200) solid++;
        portrait=solid>4096;
        if (portrait) {
          for (const [i,key] of ["base","blink"].entries())
            document.body.style.setProperty("--mio-portrait-"+key,'url("'+urls[i]+'")');
        }
        showPortrait();
      }).catch(()=>{portrait=false;showPortrait();});
    }
    const setText=msg=>{ if (detail.textContent!==msg) detail.textContent=msg; };
    function mode(value) {
      legacy=value;
      showPortrait();
      classic.setAttribute("aria-pressed",String(value));
      classic.classList.toggle("active",value);
      classic.textContent=value?"新モデル":"旧版";
      classic.title=value?"新しい組み立てモデルへ":"従来の103層モデルを使用";
      stage.classList.toggle("classic",value);
      layers.hidden=!value;
      opener.hidden=value;
      wardrobe.title=value?"旧モデルの衣装・アクセサリー":"衣装と肌の色を編集";
      for (const id of ["hMioWardrobeDrawer","hMioLayerDrawer"]) get(id).classList.remove("open");
      rig.wardrobeOpen=rig.layerDrawerOpen=false;
      wardrobe.classList.remove("active");layers.classList.remove("active");
      dirty=true;
    }
    function fallback() {
      failed=true;
      mode(true);
      classic.hidden=true;
      setText("旧版 · 組み立て素材を読込不可");
    }
    if (!window.Mio) {fallback();return null;}
    actor=new Mio.Actor();
    model=Mio.blank(true);
    try {
      const saved=localStorage.getItem(storage);
      if (saved) model=Mio.validate(JSON.parse(saved));
    } catch { /* Keep the saved value untouched while falling back to the default model. */ }
    // The initial badge and its blink should match the stage before the first save too.
    makePortrait(model);
    // A previously chosen legacy costume remains available without applying it to the new rig.
    function open(section) {
      if (dialog.open) return;
      frame=document.createElement("iframe");
      frame.title="澪の組み立てスタジオ";
      frame.src="/assets/mio/studio.html#"+section;
      dialog.replaceChildren(frame);
      paused=true;dialog.showModal();
    }
    dialog.addEventListener("close",()=>{
      paused=false;dirty=true;
      dialog.replaceChildren();frame=null;
    });
    dialog.addEventListener("click",e=>{if(e.target===dialog)dialog.close();});
    window.addEventListener("message",e=>{
      if (!frame || e.source!==frame.contentWindow || e.origin!==location.origin) return;
      if (e.data?.type==="mio:ready") frame.contentWindow.postMessage({type:"mio:init",model},location.origin);
      if (e.data?.type==="mio:close") dialog.close();
      if (e.data?.type!=="mio:apply") return;
      let next;
      try {next=Mio.validate(e.data.model);} catch {return;}
      model=next;
      try {localStorage.setItem(storage,JSON.stringify(next));} catch { /* Session-only in private browsing. */ }
      if (idle.getAttribute("aria-pressed")==="true") idle.click();
      state.mioTempExpr=null;
      state.mioExprOverride="auto";
      rig.tempGesture=null;rig.tempGestureUntil=0;rig.speakUntil=0;rig.gesture="auto";
      for (const b of stage.querySelectorAll("[data-mio-mode]")) b.classList.toggle("active",b.dataset.mioMode==="auto");
      for (const b of stage.querySelectorAll("[data-mio-gesture]")) b.classList.toggle("active",b.dataset.mioGesture==="auto");
      dialog.close();
      mode(false);
      makePortrait(next);
    });
    classic.onclick=()=>mode(!legacy);
    opener.onclick=()=>open("expression");
    mode(false);
    function draw(ts) {
      if (failed || legacy) {
        if (!failed) setText("旧版 · 103層");
        stage.classList.remove("live-art");
        return false;
      }
      if (paused || !canvas?.width || (!dirty && ts-last<30)) return true;
      last=ts;
      const choice={...model.choice};
      const expression=state.mioExprOverride==="auto" ? rig.expr : state.mioExprOverride;
      if (expression!=="neutral" || state.mioExprOverride!=="auto") {
        Object.assign(choice,Mio.data.expressions[expression]?.set || {});
      }
      const gesture=ts<rig.tempGestureUntil && rig.tempGesture ? rig.tempGesture : rig.gesture;
      if (gesture!=="auto") {
        if (choice.armR==="heart") choice.armR=choice.armL="rest";
        if (gesture==="wave") choice.armR="wave";
        if (gesture==="welcome") choice.armL="point";
        if (gesture==="glasses") choice.armR="rest";
        if (gesture==="cast") {choice.ofuda="yes";choice.armR="peace";choice.armL="wave";}
      }
      if (rig.mouthOpen>.21 && !reduced.matches) {
        choice.mouth=rig.mouthOpen>.72?"a":rig.mouthOpen>.51?"e":rig.mouthOpen>.32?"o":"i";
      }
      wide=choice.leg!=="stand" || [choice.armR,choice.armL].some(v=>["wave","point","peace","down"].includes(v));
      const liveModel={...model,choice};
      const zoom=1-.32*rig.explodeVal;
      const opt={time:ts*.001,live:!reduced.matches,x:rig.eyeX,y:rig.eyeY,gesture,
        blink:1-rig.eyeOpen,camera:{mode:wide?"full":"portrait",zoom},cover:true,
        bones:rig.showBones,explode:rig.explodeVal};
      const missing=Mio.visible(choice).some(p=>!actor.images.has(p.tile[0]));
      if (missing) {
        actor.ensure(liveModel).then(()=>dirty=true).catch(fallback);
        setText("パーツ読込中");
        return true;
      }
      if (!actor.draw(canvas,liveModel,opt)) return true;
      dirty=false;
      stage.classList.add("live-art");
      get("hMioFallbackImg").classList.add("hidden");
      setText(Mio.data.options.top[choice.top]+" · "+actor.frames.filter(l=>l.opacity>0).length+"層");
      return true;
    }
    return {draw,open,get legacy(){return legacy;},get editing(){return paused;}};
  };
})();
