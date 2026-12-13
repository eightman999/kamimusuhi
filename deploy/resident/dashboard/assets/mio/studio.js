(() => {
  "use strict";
  const $=id=>document.getElementById(id);
  const {data,visible,parts}=Mio, stage=$("stage"), canvas=$("preview"), panel=$("panel");
  const actor=new Mio.Actor();
  const embedded=parent!==window && location.protocol!=="file:";
  const requested=new URLSearchParams(location.hash.slice(1)).get("try");
  const trial=!embedded && requested && window.MIO_TRIALS && Object.hasOwn(window.MIO_TRIALS,requested)
    ? window.MIO_TRIALS[requested] : null;
  const storage=embedded?"km.mioModel":"mio.studio.draft.1"+
    (window.MIO_BUNDLE?.identity?"."+window.MIO_BUNDLE.identity:"");
  const thin=matchMedia("(max-width:820px)");
  const glyph={
    undo:"M10 5 4 11l6 6M4 11h10a6 6 0 0 1 6 6v2",
    redo:"m14 5 6 6-6 6m6-6H10a6 6 0 0 0-6 6v2",
    folder:"M3 7V5h7l2 3h9v3M3 7v12h16l3-8H7l-3 8",
    download:"M12 3v11m-5-5 5 5 5-5M4 15v5h16v-5",
    check:"m4 12 5 5L20 6",close:"M5 5l14 14M5 19 19 5",
    play:"M6 4v16l13-8Z",pause:"M8 5v14m8-14v14",
    audio:"M3 10v4m4-7v10m5-14v18m5-15v12m4-8v4",
    sliders:"M3 6h6m4 0h8M9 3v6M3 17h11m4 0h3m-7-3v6",
    minus:"M5 12h14",plus:"M5 12h14M12 5v14",
    flip:"M12 3v18M3 18h6V6ZM21 18h-6V6Z",
    bones:"M9 5a3 3 0 1 0 6 0 3 3 0 1 0-6 0M5 12l7-2 7 2m-7-2v6m-6 5 6-5 6 5",
    layers:"m2 7 10-5 10 5-10 5Zm0 5 10 5 10-5M2 17l10 5 10-5",
    expand:"M9 4H4v5m11-5h5v5M4 15v5h5m6 0h5v-5",
    reset:"M4 4v6h6M4 10a8 8 0 1 1 .9 6",
    face:"M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M8 10v1m8-1v1m-7 4q3 3 6 0",
    pose:"M10 5a3 3 0 1 0 6 0 3 3 0 1 0-6 0M4 8l6 4 5-1 5-5m-5 5-3 5-6 5m6-5 6 5",
    fit:"m9 3-7 4 3 5 2-1v10h10V11l2 1 3-5-7-4a3 3 0 0 1-6 0Z",
    jewel:"M3 8 7 3h10l4 5-9 13ZM3 8h18M7 3l5 18L17 3",
    photo:"M3 5h18v14H3ZM3 17l5-6 4 4 3-3 6 6M15 8h.5",
    eye:"M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12ZM9 12a3 3 0 1 0 6 0 3 3 0 1 0-6 0",
    hide:"M3 3l18 18M6 6l-4 6q5 8 12 7m-4-14q8-1 12 7l-3 4",
    code:"m8 6-6 6 6 6m8-12 6 6-6 6m-3-15L10 21",
    pin:"M5 12a7 7 0 1 1 14 0 7 7 0 1 1-14 0M12 2v6m0 8v6M2 12h6m8 0h6"
  };
  const tag=(name,cls="",text="")=>{
    const el=document.createElement(name);
    if (cls) el.className=cls;
    if (text) el.textContent=text;
    return el;
  };
  function icon(key) {
    const el=document.createElementNS("http://www.w3.org/2000/svg","svg");
    for (const [k,v] of Object.entries({width:19,height:19,viewBox:"0 0 24 24",fill:"none",
      stroke:"currentColor","stroke-width":1.65,"stroke-linecap":"round","stroke-linejoin":"round","aria-hidden":"true"}))
      el.setAttribute(k,v);
    const path=document.createElementNS(el.namespaceURI,"path");
    path.setAttribute("d",glyph[key]);
    el.append(path);
    return el;
  }
  document.querySelectorAll("[data-icon]").forEach(b=>b.prepend(icon(b.dataset.icon)));
  document.documentElement.style.setProperty("--thumb",'url("'+Mio.asset("thumbs.webp")+'")');
  document.documentElement.style.setProperty("--tiles",data.thumbs.cols*100+"% "+data.thumbs.rows*100+"%");
  function thumb(key) {
    const el=tag("span","thumb"), t=data.thumbs, [x,y]=t.index[key];
    el.style.backgroundPosition=x/(t.cols-1)*100+"% "+y/(t.rows-1)*100+"%";
    return el;
  }
  function button(label,fn,cls="",sym="") {
    const b=tag("button",cls);
    b.type="button";
    if (sym) b.append(icon(sym));
    if (label) b.append(label);
    b.onclick=fn;
    return b;
  }
  function iconButton(title,sym,fn) {
    const b=button("",fn,"icon",sym);
    b.title=title;b.setAttribute("aria-label",title);
    return b;
  }
  function pressed(el,v) { el.setAttribute("aria-pressed",String(!!v));return el; }
  function toast(msg,ms=2800) {
    const el=$("toast");el.textContent=msg;el.hidden=false;
    clearTimeout(toast.timer);
    toast.timer=setTimeout(()=>el.hidden=true,ms);
  }
  let model=Mio.blank(true);
  try {
    if (trial) model=Mio.tryOn(trial);
    else {
      const stored=localStorage.getItem(storage);
      if (stored) model=Mio.validate(JSON.parse(stored));
      else if (window.MIO_BUNDLE?.seed) model=Mio.validate(window.MIO_BUNDLE.seed);
    }
  } catch { toast("保存設定を開けなかったため、標準状態で開始しました"); }
  const camera={mode:"bust",zoom:1,x:0,y:0,flip:false};
  const history=[],future=[];
  const reduced=matchMedia("(prefers-reduced-motion: reduce)");
  let live=!reduced.matches, speech=false, bones=false, explode=false;
  let tab="expression", selected=null, target="parts", solo=false;
  let dirty=true, ready=false, seq=0,time=0,last=0,px=0,py=0,x=0,y=0;
  let gesture=null,drag=null,running=true;
  const current=()=>JSON.stringify(model);
  const initial=current();
  function remember(before) {
    if (before===current()) return;
    history.push(before);
    if (history.length>80) history.shift();
    future.length=0;
    persist();
  }
  function persist() {
    $("undo").disabled=!history.length;
    $("redo").disabled=!future.length;
    if (trial) {
      $("status").textContent="試着中 · 保存は書き出しから";
      return;
    }
    if (embedded) {
      $("status").textContent=initial===current()?"":"編集中";
      return;
    }
    try {
      localStorage.setItem(storage,current());
      $("status").textContent="この端末に保存済み";
    } catch { $("status").textContent="JSON で保存できます"; }
  }
  function undo(reverse=false) {
    const from=reverse?future:history, to=reverse?history:future;
    if (!from.length) return;
    to.push(current());model=JSON.parse(from.pop());
    persist();refresh();
  }
  $("undo").onclick=()=>undo();
  $("redo").onclick=()=>undo(true);
  function mutate(fn,redraw=true) {
    const before=current();
    fn();remember(before);
    if (redraw) refresh(); else dirty=true;
  }
  function choice(key,v) {
    mutate(()=>Mio.setChoice(model,key,v));
    if (["armR","armL"].includes(key) && v==="heart") toast("両手をハートに切り替えました");
    if (key==="leg") framing("full");
  }
  function use(group,key) {
    mutate(()=>Mio.preset(model,group,key));
    if (group==="looks") framing("full");
  }
  function matches(group,key) {
    const values=group==="looks"?{...data.defaults,...data[group][key].set}:data[group][key].set;
    return Object.entries(values).every(([k,v])=>model.choice[k]===v);
  }
  function framing(mode) {
    Object.assign(camera,{mode,x:0,y:0,zoom:1});
    document.querySelectorAll("[data-camera]").forEach(b=>pressed(b,b.dataset.camera===mode));
    zoom(1);
  }
  function zoom(ratio) {
    camera.zoom=Math.min(5,Math.max(.38,ratio));
    $("zoom").textContent=Math.round(camera.zoom*100)+"%";dirty=true;
  }
  function sizeCanvas() {
    const rect=canvas.getBoundingClientRect();
    const dpr=Math.min(devicePixelRatio||1,2,2000/Math.max(1,rect.width));
    const w=Math.round(rect.width*dpr), h=Math.round(rect.height*dpr);
    camera.gutter=Math.min(h*.19,(thin.matches?43:63)*dpr);
    if (w>0 && h>0 && (canvas.width!==w || canvas.height!==h)) {
      canvas.width=w;canvas.height=h;dirty=true;
    }
  }
  const obs=new ResizeObserver(sizeCanvas);
  obs.observe(stage);
  function draw() {
    if (!ready) return;
    const picking=tab==="layers" && target==="parts";
    const opt={time,live,x,y,speech,bones,gesture,camera,cover:true,quality:live?"medium":"high",
      explode:explode?Number($("separation").value)/100:0,
      selected:picking?selected:null,solo:picking && solo?selected:null};
    actor.draw(canvas,model,opt);dirty=false;
  }
  function animate(ts) {
    requestAnimationFrame(animate);
    if (document.hidden || !running) return;
    const dt=Math.min(.05,(ts-last)/1000);
    if (!dirty && (!live || dt<.018)) return;
    last=ts;
    if (live && !drag) {
      time+=dt;
      x+=(px-x)*Math.min(1,dt*7);y+=(py-y)*Math.min(1,dt*7);
    }
    draw();
  }
  function play(v) {
    live=v;
    $("play").replaceChildren(icon(live?"pause":"play"));
    $("play").title=live?"一時停止":"動きを再生";
    $("play").setAttribute("aria-label",$("play").title);
    if (!live) { speech=false;pressed($("speak"),false); }
    dirty=true;
  }
  $("play").onclick=()=>play(!live);
  $("speak").onclick=()=>{
    if (!live) play(true);
    pressed($("speak"),speech=!speech);
    toast(speech?"あ・い・う・え・お の口パクを再生中":"選択した口形に戻しました");
  };
  $("bones").onclick=()=>{pressed($("bones"),bones=!bones);dirty=true;if (tab==="layers") renderPanel();};
  $("flip").onclick=()=>{pressed($("flip"),camera.flip=!camera.flip);dirty=true;};
  $("explode").onclick=()=>{
    pressed($("explode"),explode=!explode);
    $("spread").hidden=!explode;
    if (explode && camera.mode==="bust") zoom(.74);
    if (!explode && camera.zoom===.74) zoom(1);
    if (tab==="layers") renderPanel();
    dirty=true;
  };
  $("separation").oninput=()=>dirty=true;
  $("clean").onclick=()=>pressed($("clean"),document.body.classList.toggle("wide"));
  $("minus").onclick=()=>zoom(camera.zoom/1.2);
  $("plus").onclick=()=>zoom(camera.zoom*1.2);
  $("zoom").onclick=()=>framing(camera.mode);
  document.querySelectorAll("[data-camera]").forEach(b=>b.onclick=()=>framing(b.dataset.camera));
  function at(e) {
    const r=canvas.getBoundingClientRect();
    return [(e.clientX-r.left)*canvas.width/r.width,(e.clientY-r.top)*canvas.height/r.height];
  }
  canvas.addEventListener("wheel",e=>{
    e.preventDefault();
    const [u,v]=at(e);
    const a=Mio.inverse(Mio.view(canvas,camera),u,v);
    zoom(camera.zoom*Math.exp(-e.deltaY*.0017));
    const b=Mio.inverse(Mio.view(canvas,camera),u,v);
    camera.x+=b[0]-a[0];camera.y+=b[1]-a[1];
  },{passive:false});
  canvas.onpointerdown=e=>{
    if (!ready || !actor.camera || drag || e.button!==0) return;
    const [x,y]=at(e);
    let hit=true;
    if (tab==="layers" && target==="parts" && !e.shiftKey) {
      const id=solo?selected:actor.pick(x,y);
      hit=!!id;
      if (id) chooseTarget(id);
    }
    const edit=hit && tab==="layers" && selected && !e.shiftKey && selected!=="stage_lake";
    const origin=edit?model[target][selected]||{}:camera;
    drag={id:e.pointerId,x,y,dx:origin.x||0,dy:origin.y||0,edit,before:current()};
    canvas.setPointerCapture(e.pointerId);canvas.classList.add("dragging");
  };
  canvas.onpointermove=e=>{
    const [u,v]=at(e);
    if (!drag) { px=u/canvas.width*2-1;py=v/canvas.height*2-1;return; }
    if (e.pointerId!==drag.id) return;
    const dx=(u-drag.x)/actor.camera[0], dy=(v-drag.y)/actor.camera[3];
    if (Math.abs(dx)+Math.abs(dy)<1.2) return;
    const obj=drag.edit?(model[target][selected]||={}):camera;
    obj.x=Math.min(4096,Math.max(-4096,Math.round(drag.dx+dx)));
    obj.y=Math.min(4096,Math.max(-4096,Math.round(drag.dy+dy)));
    if (drag.edit) for (const k of ["x","y"]) {
      $("adj-"+k).value=obj[k]; $("num-"+k).value=obj[k];
    }
    dirty=true;
  };
  canvas.onlostpointercapture=()=>{
    if (drag?.edit) remember(drag.before);
    drag=null;canvas.classList.remove("dragging");dirty=true;
  };
  canvas.onpointerleave=()=>{px=py=0;};

  const tabs=[
    ["expression","表情","face"],["pose","ポーズ","pose"],["outfit","衣装","fit"],
    ["style","髪・装飾","jewel"],["stage","舞台","photo"],["layers","分解","layers"]
  ];
  const fields={
    expression:["eyeR","eyeL","brow","iris","mouth","blush"],
    pose:["armR","armL","leg"],outfit:["top","bottom","sleeve","tights","skin","fit"],
    style:["hair","fringe","glasses","ears","earrings","pin","clip","choker","cuff","chain","ofuda"],
    stage:["scene","halo","fx","petals","grid","ore","panels","prop"]
  };
  function switchTab(id) {
    tab=id;
    solo=false;
    if (id==="pose") framing("full");
    if (id==="expression" && camera.mode==="full") framing("bust");
    renderPanel(true);dirty=true;
  }
  for (const [id,label,sym] of tabs) {
    const b=button(label,()=>switchTab(id),"",sym);
    b.dataset.tab=id;$("tabs").append(b);
  }
  function looks(host) {
    host.replaceChildren();
    for (const [key,v] of Object.entries(data.looks)) {
      const b=pressed(button("",()=>use("looks",key),"look"),matches("looks",key));
      b.dataset.look=key;
      b.append(thumb("look_"+key),tag("span","",v.label));host.append(b);
    }
  }
  function section(label,value="",host=panel) {
    const box=tag("section","section"),line=tag("div","line");
    line.append(tag("h3","",label),tag("span","value",value));box.append(line);host.append(box);return box;
  }
  function cards(key,label,art,cols=4) {
    const group=key==="expressions" || key==="outfits";
    const options=group?data[key]:data.options[key];
    const currentId=group?Object.keys(options).find(k=>matches(key,k)):model.choice[key];
    const active=group?options[currentId]?.label||"カスタム":options[currentId];
    const box=section(label,active);
    const row=tag("div","cards");row.style.setProperty("--cols",cols);
    for (const [id,item] of Object.entries(options)) {
      if (key==="expressions" && id==="closed") continue;
      const title=group?item.label:item;
      const b=pressed(button("",()=>group?use(key,id):choice(key,id),"card"),id===currentId);
      b.dataset.key=key;b.dataset.val=id;b.title=title;
      const caption=tag("span","caption");
      if (currentId===id) caption.append(icon("check"));
      caption.append(title);
      const t=id==="none"?tag("span","thumb"):thumb(art+"_"+id);
      if (id==="none") {t.style.backgroundImage="none";t.style.display="grid";t.style.placeItems="center";t.append(icon("hide"));}
      b.append(t,caption);row.append(b);
    }
    box.append(row);
  }
  function options(key,label) {
    const c=model.choice[key],box=section(label), row=tag("div","choices");
    for (const [id,text] of Object.entries(data.options[key])) {
      const b=pressed(button(text,()=>choice(key,id)),id===c);
      b.dataset.key=key;b.dataset.val=id;
      row.append(b);
    }
    box.append(row);
  }
  function toggle(host,label,on,fn,id) {
    const row=tag("label","toggle",label), input=tag("input");
    input.type="checkbox";input.checked=on;input.id=id;
    input.onchange=()=>fn(input.checked);
    row.append(input);host.append(row);return input;
  }
  function toggles(label,items) {
    const box=section(label);
    for (const [key,title] of items) {
      const input=toggle(box,title,model.choice[key]==="yes",v=>choice(key,v?"yes":"no"),"switch-"+key);
      input.disabled=(key==="cuff" && model.choice.ears==="no") ||
        (key==="chain" && model.choice.glasses==="none");
    }
  }
  function renderPanel(reset=false) {
    const scroll=reset?0:panel.scrollTop;
    const focus=document.activeElement, prev=(focus?.dataset?.key ? [focus.dataset.key,focus.dataset.val] : null);
    const restoreId=panel.contains(focus) ? focus.id : "";
    const open=new Set([...panel.querySelectorAll("details[open]")].map(d=>d.dataset.group));
    panel.replaceChildren();
    stage.classList.toggle("editing",tab==="layers");
    stage.classList.toggle("transparent",model.choice.scene==="none");
    for (const b of $("tabs").children) pressed(b,b.dataset.tab===tab);
    looks($("looks"));
    if (tab==="expression") {
      cards("expressions","表情セット","expr");
      const close=pressed(button("両目を閉じる",()=>use("expressions","closed"),"subtle"),matches("expressions","closed"));
      close.dataset.key="expressions";close.dataset.val="closed";panel.firstChild.querySelector(".line").append(close);
      options("mouth","口の形・母音");
      options("eyeR","右目");options("eyeL","左目");
      options("brow","眉");options("iris","瞳の色");toggles("頬",[["blush","頬紅"]]);
    } else if (tab==="pose") {
      panel.append(tag("p","hint","左右は澪から見た向きです。ハートを選ぶと両手が連動します。"));
      cards("armR","右手","arm");cards("armL","左手","arm");
      cards("leg","脚のポーズ","leg",5);
    } else if (tab==="outfit") {
      if (thin.matches) {
        const box=section("コーデ"), row=tag("div","mobile-looks");looks(row);box.append(row);
      }
      cards("outfits","衣装セット","outfit",3);
      cards("skin","肌の色","skin");
      options("top","上着");options("bottom","ボトムス");options("sleeve","袖");
      options("fit","上着のサイズ");options("tights","レッグウェア");
    } else if (tab==="style") {
      cards("hair","後ろ髪","hair",5);
      options("fringe","前髪");options("glasses","眼鏡");
      options("pin","飾り石と房");options("clip","ヘアピン");
      options("choker","チョーカー");options("earrings","耳飾り");
      toggles("細部",[["ears","狐耳"],["cuff","耳のピアス"],["chain","眼鏡チェーン"],["ofuda","光札"]]);
    } else if (tab==="stage") {
      options("scene","背景");options("halo","光輪");options("fx","浮遊結晶");
      toggles("演出",[["petals","桜吹雪"],["panels","ホログラム"],["grid","投影床"],["ore","結晶群"]]);
      cards("prop","小道具","prop");
      panel.append(tag("p","hint","小道具の位置や角度は「分解」で選んで調整できます。"));
    } else layerPanel(open);
    updateCounts();
    if (prev) panel.querySelector('[data-key="'+prev[0]+'"][data-val="'+prev[1]+'"]')?.focus({preventScroll:true});
    else if (restoreId) $(restoreId)?.focus({preventScroll:true});
    panel.scrollTop=scroll;
  }
  function updateCounts() {
    const shown=actor.frame(model,{live:false}).layers.filter(l=>l.opacity>0).length;
    $("counts").replaceChildren(tag("strong","",String(shown)), " 層を表示　/　全 "+data.parts.length+" 層");
  }

  const jointNames={root:"全体",stage:"舞台",body:"胴",waist:"腰",head:"頭",hair:"後ろ髪"};
  for (const [stem,name] of Object.entries({ear:"耳",eye:"目",upper:"肩",elbow:"肘",hand:"手首",thigh:"股関節",shin:"膝",foot:"足首"})) {
    jointNames[stem+"R"]="右"+name;jointNames[stem+"L"]="左"+name;
  }
  function slider(box,key,label,min,max,step,value,apply,precise=true) {
    const row=tag("div","slider"),range=tag("input"),name=tag("label","",label);
    const out=tag(precise?"input":"output");
    Object.assign(range,{type:"range",min,max,step,value,id:"adj-"+key});
    name.htmlFor=range.id;
    if (precise) {
      Object.assign(out,{type:"number",min,max,step,value,id:"num-"+key});
      out.setAttribute("aria-label",label+"の数値");
    } else out.value=value;
    let start;
    range.oninput=()=>{
      start ??= current();out.value=range.value;apply(+range.value);dirty=true;
    };
    range.onchange=()=>{ if (start) remember(start);start=null;updateCounts(); };
    if (precise) out.onchange=()=>{
      const num=Number(out.value);
      if (!Number.isFinite(num) || out.value==="") {out.value=range.value;return;}
      range.value=String(Math.max(min,Math.min(max,num)));
      out.value=range.value; mutate(()=>apply(+out.value),false);updateCounts();
    };
    row.append(name,range,out);box.append(row);
  }
  function chooseTarget(id) {
    selected=id;renderPanel(true);dirty=true;
  }
  function library() {
    const box=modal("すべてのパーツ",true);
    const filters=tag("div","row"), finder=tag("input"), select=tag("select");
    Object.assign(finder,{type:"search",placeholder:"名前・色・ポーズ・ID で検索",id:"allParts"});
    finder.setAttribute("aria-label","非表示の差分を含めてパーツを検索");
    select.setAttribute("aria-label","パーツの分類");
    select.add(new Option("全分類",""));
    for (const [id,name] of Object.entries(data.groups)) select.add(new Option(name,id));
    filters.append(finder,select);
    const grid=tag("div","library-grid");
    const nav=tag("div","library-nav"), count=tag("span");
    const back=button("前へ",()=>{page--;show();},"textbtn");
    const next=button("次へ",()=>{page++;show();},"textbtn");
    count.setAttribute("aria-live","polite");
    nav.append(back,count,next);
    box.append(filters,tag("p","hint","選ぶと、そのパーツに必要な差分だけを切り替えます。元に戻す操作も使えます。"),grid,nav);
    let page=0;
    const size=20;
    const catalog=data.parts.map(p=>{
      const words=p.rules.flatMap(([key,v])=>[v].flat().map(val=>data.options[key][val]));
      return {p,terms:[p.id,p.label,data.groups[p.group],...words].join(" ").toLowerCase()};
    });
    function pick(p) {
      $("modal").close();
      target="parts";selected=p.id;solo=false;
      const face=["mouth","brows","eyeL","eyeR","face","glasses","earrings","ears","hairpins"].includes(p.group);
      framing(face?"face":p.arm || p.group.startsWith("Legs_") || p.group==="skirt" || p.bone==="stage"?"full":"bust");
      mutate(()=>Mio.activate(model,p));
      panel.scrollTop=0;
    }
    function show() {
      const terms=finder.value.toLowerCase().trim().split(/\s+/);
      const matches=catalog.filter(({p,terms:words})=>(!select.value || select.value===p.group)
        && terms.every(term=>words.includes(term)));
      const start=page*size,end=Math.min(start+size,matches.length);
      back.disabled=page===0;next.disabled=end>=matches.length;
      count.textContent=matches.length?(start+1)+"–"+end+" / "+matches.length+" 層":"該当なし";
      grid.replaceChildren();
      for (const {p} of matches.slice(start,end)) {
        const b=button("",()=>pick(p),"library-tile"),art=tag("canvas");
        b.title=p.id+"　"+p.w+" × "+p.h+" px";
        b.dataset.activate=p.id;
        b.append(art,tag("small","",data.groups[p.group]),tag("strong","",p.label));
        if (Mio.active(p,model.choice)) b.classList.add("current");
        grid.append(b);
        art.width=240;art.height=160;
        const [i,u,v]=p.tile;
        const z=Math.min(222/p.w,146/p.h),w=p.w*z,h=p.h*z;
        actor.load(i).then(src=>{
          if (!art.isConnected) return;
          const ctx=art.getContext("2d");
          ctx.imageSmoothingQuality="high";
          ctx.drawImage(src,u,v,p.w,p.h,(240-w)/2,(160-h)/2,w,h);
        }).catch(()=>{b.disabled=true;b.title="このパーツを読み込めませんでした";});
      }
      if (!matches.length) grid.append(tag("p","hint","検索語か分類を変えてください。"));
      grid.scrollTop=0;
    }
    select.onchange=finder.oninput=()=>{page=0;show();};
    show();
    if (!thin.matches) finder.focus();
  }
  function layerPanel(open) {
    const stack=visible(model.choice).reverse();
    const list=new Map();
    const rows=tag("div","choices");
    for (const [key,label] of [["parts","パーツ"],["joints","関節"]]) {
      const b=pressed(button(label,()=>{target=key;solo=false;chooseTarget(null);}),key===target);
      b.dataset.target=key;rows.append(b);
    }
    const buttonExplode=pressed(button("分解表示",()=>$("explode").click()),explode);
    const buttonBones=pressed(button("骨格表示",()=>$("bones").click()),bones);
    rows.append(buttonExplode,buttonBones);
    panel.append(rows);
    const browse=button("全 "+data.parts.length+" 層から探す",library,"textbtn","layers");
    browse.id="library";panel.append(browse);
    const sprite=target==="parts";
    if (sprite) {
      for (const p of stack) {
        if (!list.has(p.group)) list.set(p.group,[]);
        list.get(p.group).push([p.id,p.label]);
      }
      if (!stack.some(p=>p.id===selected)) selected=stack.find(p=>p.id==="pinCrystal")?.id || stack[0]?.id;
    } else {
      list.set("joints",Object.entries(jointNames));
      if (!Object.hasOwn(jointNames,selected)) selected="head";
    }
    const name=sprite?parts.get(selected).label:jointNames[selected];
    const box=tag("div","edit"), head=tag("div","row");
    head.append(tag("strong","",name));
    if (sprite) {
      const alone=pressed(button("単独",()=>{solo=!solo;dirty=true;renderPanel();},"subtle"),solo);
      alone.title="選択中のパーツだけを確認";alone.id="solo";
      if (window.mioMaterials) {
        const swap=button("素材",()=>window.mioMaterials({actor,p:parts.get(selected),model,modal,tag,button,download}),"subtle");
        swap.id="materials";swap.title="パーツの PNG を保存・差し替え";
        head.append(swap);
      }
      head.append(alone);
    }
    const reset=iconButton("この調整を戻す","reset",()=>mutate(()=>delete model[target][selected]));
    const edit=model[target][selected]||{};
    const hide=iconButton(edit.hidden?"表示する":"非表示にする",edit.hidden?"hide":"eye",
      ()=>mutate(()=>{(model[target][selected]||={}).hidden=!edit.hidden;}));
    hide.id="hide";reset.id="resetLayer";
    head.append(hide,reset);box.append(head);
    const params=[
      ["x","位置 X",-1920,1920,1,0],["y","位置 Y",-2560,2560,1,0],
      ["angle","回転 °",-180,180,.5,0],["scale","倍率",.1,5,.01,1],
      ["opacity","不透明度",0,1,.01,1],["px","支点 X",-1200,1200,1,0],["py","支点 Y",-1500,1500,1,0]
    ];
    for (const [k,label,min,max,step,start] of params)
      slider(box,k,label,min,max,step,edit[k]??start,v=>(model[target][selected]||={})[k]=v);
    panel.append(box);
    panel.append(tag("p","hint",sprite?
      "絵をタップして選択、ドラッグで移動。位置と支点は元の位置からの差分です。Shift を押しながらドラッグで画面を移動できます。":
      "親の関節を動かすと、その先のパーツも一緒に動きます。ハートの指先などを離さないように調整してください。"));
    const search=tag("input"), finder=tag("div","row");
    Object.assign(search,{type:"search",placeholder:"名前や ID で検索",id:"filter"});
    search.setAttribute("aria-label","レイヤーを検索");finder.append(search);panel.append(finder);
    for (const [group,items] of list) {
      const fold=tag("details"), label=tag("summary","",data.groups[group]||"関節");
      fold.dataset.group=group;
      fold.open=group==="joints" || open.has(group) || items.some(([id])=>id===selected);
      label.append(tag("span","",String(items.length)));fold.append(label);
      for (const [id,label] of items) {
        const line=tag("div","tree");
        line.dataset.search=(id+label+(data.groups[group]||"")).toLowerCase();
        const pick=pressed(button(label,()=>chooseTarget(id)),id===selected);
        pick.title=id;pick.dataset.part=id;
        if (sprite) {
          const p=parts.get(id);
          pick.append(tag("span","",p.w+" × "+p.h));
        }
        const toggle=iconButton("表示切替 "+label,model[target][id]?.hidden?"hide":"eye",()=>{
          mutate(()=>{const e=model[target][id]||={};e.hidden=!e.hidden;});
        });
        if (model[target][id]?.hidden) toggle.setAttribute("aria-pressed","false");
        line.append(pick,toggle);fold.append(line);
      }
      panel.append(fold);
    }
    search.oninput=()=>{
      const s=search.value.trim().toLowerCase();
      for (const row of panel.querySelectorAll(".tree")) row.hidden=!row.dataset.search.includes(s);
      for (const fold of panel.querySelectorAll("details")) {
        fold.hidden=!fold.querySelector(".tree:not([hidden])");
        if (s && !fold.hidden) fold.open=true;
      }
    };
  }
  async function refresh() {
    const n=++seq;
    renderPanel();
    ready=false;
    const waiting=setTimeout(()=>{if(n===seq)$("loader").hidden=false;},140);
    try {
      await actor.ensure(model);
      if (n!==seq) return;
      ready=true;
      sizeCanvas();draw();
    } catch (err) {
      if (n===seq) toast(err.message+"。再読込してお試しください。",7500);
    } finally {
      clearTimeout(waiting);
      if (n===seq) $("loader").hidden=true;
    }
  }
  function clear() {
    if (tab==="layers") {
      model.parts={};model.joints={};solo=false;
    } else {
      for (const key of fields[tab]) model.choice[key]=data.defaults[key];
      if (tab==="stage") Object.assign(model.choice,data.scene);
    }
  }
  $("clear").onclick=()=>mutate(clear);
  $("reset").onclick=()=>{
    mutate(()=>{model=Mio.blank(true);solo=false;});
    if (explode) $("explode").click();
    if (bones) $("bones").click();
    if (camera.flip) $("flip").click();
    framing("bust");toast("初期状態に戻しました。元に戻す操作も使えます");
  };
  function modal(title,wide=false) {
    $("modal").classList.toggle("library",wide);
    $("modalTitle").textContent=title;$("modalBody").replaceChildren();
    $("modal").showModal();return $("modalBody");
  }
  $("dismiss").onclick=()=>$("modal").close();
  $("modal").onclick=e=>{if(e.target===$("modal") && (e.offsetX<0 || e.offsetY<0 ||
    e.offsetX>e.target.clientWidth || e.offsetY>e.target.clientHeight)) $("modal").close();};
  $("motion").onclick=()=>{
    const box=modal("動きの設定"),m=model.motion;
    toggle(box,"自動まばたき",m.blink,v=>mutate(()=>m.blink=v,false),"blink");
    for (const [key,title,low,high,step] of [
      ["breath","呼吸",0,2,.05],["wind","髪と飾り",0,2,.05],["follow","視線追従",0,2,.05],
      ["tilt","首の傾き",-12,12,.25],["gazeX","視線 X",-1,1,.05],["gazeY","視線 Y",-1,1,.05]
    ]) slider(box,"motion-"+key,title,low,high,step,m[key],v=>m[key]=v,false);
    box.append(tag("p","hint","呼吸・揺れ・追従は再生時に反映します。首の傾きと視線の調整値は静止画にも反映します。"));
    box.append(button("動きを戻す",()=>{
      mutate(()=>model.motion=Mio.blank().motion);$("modal").close();
    },"textbtn","reset"));
  };
  function download(blob,filename) {
    const a=tag("a"),url=URL.createObjectURL(blob);
    a.download=filename;a.href=url;document.body.append(a);a.click();a.remove();
    setTimeout(()=>URL.revokeObjectURL(url),30000);
  }
  async function png(model,noStage) {
    const output=tag("canvas");output.width=data.width;output.height=data.height;
    await actor.ensure(model);
    const worker=new Mio.Actor();worker.images=actor.images;
    if (!worker.draw(output,model,{live:false,noStage,camera:{mode:"paper"}})) throw new Error("画像を読み込めませんでした");
    return new Promise((resolve,reject)=>output.toBlob(
      img=>img?resolve(img):reject(new Error("PNG を作成できませんでした")),"image/png"));
  }
  // Browser source with just this pose plus the closing lashes. It contains no
  // editor, storage dependency or network requests, even when opened from disk.
  async function liveHTML(model,withStage) {
    await actor.ensure(model);
    const partSet=visible(model.choice).filter(p=>withStage || p.bone!=="stage");
    for (const p of data.parts) {
      if (["eyeR_closed","eyeL_closed"].includes(p.id) && !partSet.includes(p)) partSet.push(p);
    }
    partSet.sort((a,b)=>a.order-b.order);
    const spec={version:1,width:data.width,height:data.height,origin:data.origin,joints:data.joints,
      defaults:model.choice,scene:{},options:data.options,parts:[],atlases:[]};
    const images={}, tile=tag("canvas"), c=tile.getContext("2d");
    for (const [index,p] of partSet.entries()) {
      tile.width=p.w;tile.height=p.h;
      const [i,x,y]=p.tile;
      c.drawImage(actor.images.get(i),x,y,p.w,p.h,0,0,p.w,p.h);
      const file=p.id+".png";
      images[file]=tile.toDataURL("image/png");
      spec.atlases.push({file,width:p.w,height:p.h});
      const copy={...p,tile:[index,0,0]};
      delete copy.rules;
      spec.parts.push(copy);
    }
    function show(m) {
      const el=document.getElementById("mio"), actor=new Mio.Actor();
      let px=0,py=0,x=0,y=0,last=0;
      let live=!matchMedia("(prefers-reduced-motion: reduce)").matches;
      let mode="full";
      function resize() {
        const dpr=Math.min(2,devicePixelRatio||1);
        el.width=Math.max(1,Math.round(innerWidth*dpr));
        el.height=Math.max(1,Math.round(innerHeight*dpr));last=0;
      }
      resize();addEventListener("resize",resize);
      addEventListener("pointermove",e=>{px=e.clientX/innerWidth*2-1;py=e.clientY/innerHeight*2-1;});
      addEventListener("pointerout",()=>px=py=0);
      function crop() {mode=mode==="full"?"bust":"full";last=0;}
      el.ondblclick=crop;
      addEventListener("keydown",e=>{
        if (e.code==="Space") {live=!live;last=0;}
        if (e.code==="KeyF") crop();
      });
      function animate(t) {
        if (!last || live && t-last>=26) {
          last=t;x+=(px-x)*.23;y+=(py-y)*.23;
          actor.draw(el,m,{time:t/1000,live,x,y,camera:{mode},cover:true,quality:"high"});
        }
        requestAnimationFrame(animate);
      }
      actor.ensure(m).then(()=>requestAnimationFrame(animate));
    }
    const code="window.MIO_DATA="+JSON.stringify(spec)+";window.MIO_FILES="+JSON.stringify(images)+
      ";("+Mio.installMio.toString()+")();("+show.toString()+")("+JSON.stringify(model)+");";
    const head='<!doctype html><html lang="ja"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>澪 · Live</title><style>body{margin:0;background:transparent;overflow:hidden}canvas{display:block;width:100vw;height:100vh}</style><canvas id="mio" aria-label="澪"></canvas>';
    return new Blob([head,"<script>",code,"</scr"+"ipt></html>"],{type:"text/html;charset=utf-8"});
  }
  $("export").onclick=()=>{
    const box=modal("書き出し"),msg=tag("p","","");
    msg.id="result";msg.setAttribute("role","status");
    const config=Mio.validate(model);
    const lines=[
      ["json","code","組み立て設定","表情・衣装・位置・動きを JSON で保存","Mio-look.json"],
      ["png","photo","澪だけの透過 PNG","背景と演出を除いた全身　1920 × 2560","Mio-character.png"],
      ["scene","photo","舞台付き PNG","表示中の背景・小道具・演出を含む全体","Mio-scene.png"],
      ["live","play","動くアバター HTML","操作パネルなし・配信用の透過表示にも対応","Mio-live.html"],
      ["psd","layers","選択したパーツの PSD","表示中のパーツを位置合わせ済みで保存","Mio-look.psd"]
    ];
    for (const [key,sym,title,desc,file] of lines) {
      const b=button("",async()=>{
        const buttons=box.querySelectorAll("button");
        buttons.forEach(el=>el.disabled=true);msg.textContent="書き出し中…";
        try {
          let blob;
          if (key==="json") blob=new Blob([JSON.stringify(config,null,2)+"\n"],{type:"application/json"});
          if (key==="png" || key==="scene") blob=await png(config,key==="png");
          if (key==="live") blob=await liveHTML(config,$("withStage").checked);
          if (key==="psd") blob=await Mio.savePSD(actor,config,$("withStage").checked,
            percent=>msg.textContent="レイヤーを作成中　"+percent+"%");
          if (!blob?.size) throw new Error("書き出せませんでした");
          download(blob,file);
          msg.textContent=file+" を作成しました";
        } catch(err) {msg.textContent=err.message;}
        finally {buttons.forEach(el=>el.disabled=false);}
      },"bigrow",sym);
      b.dataset.save=key;
      const label=tag("span","",title);label.append(tag("small","",desc));b.append(label);box.append(b);
    }
    toggle(box,"PSD・ライブ HTML に舞台と小道具を含める",false,()=>{},"withStage");
    box.append(tag("p","hint","静止画と PSD は基準姿勢で出力します。表示倍率・左右反転・分解表示・一時的な動きは含みません。"),msg);
  };
  $("import").onclick=()=>$("file").click();
  $("file").onchange=async e=>{
    const file=e.target.files[0];e.target.value="";
    if (!file) return;
    try {
      if (file.size>2000000) throw new Error("組み立て設定の JSON を指定してください");
      const imported=Mio.validate(JSON.parse(await file.text()));
      mutate(()=>model=imported);
      framing("full");toast("組み立て設定を読み込みました");
    } catch(err) {
      toast(err instanceof SyntaxError?"正しい JSON ファイルを指定してください":err.message);
    }
  };
  if (embedded) {
    $("apply").hidden=$("close").hidden=false;
    $("apply").onclick=()=>parent.postMessage({type:"mio:apply",model:Mio.validate(model)},location.origin);
    $("close").onclick=()=>parent.postMessage({type:"mio:close"},location.origin);
  } else $("export").classList.add("accent");
  document.addEventListener("keydown",e=>{
    if ($("modal").open || ["INPUT","SELECT","TEXTAREA"].includes(e.target.tagName)) return;
    if ((e.metaKey||e.ctrlKey) && e.key.toLowerCase()==="z") {e.preventDefault();undo(e.shiftKey);}
    if (e.key==="Escape" && document.body.classList.contains("wide")) $("clean").click();
    if (e.code==="Space" && e.target===document.body) {e.preventDefault();play(!live);}
  });
  thin.addEventListener("change",()=>renderPanel());
  if (embedded) {
    const entry=location.hash.slice(1);
    if (tabs.some(([id])=>id===entry)) tab=entry;
    window.addEventListener("message",e=>{
      if (e.source!==parent || e.origin!==location.origin || e.data?.type!=="mio:init") return;
      try {model=Mio.validate(e.data.model);refresh();} catch {toast("設定を読み込めませんでした");}
    });
    parent.postMessage({type:"mio:ready"},location.origin);
  }
  if (trial) {
    tab=trial.tab;framing(trial.camera);
    toast("原画帳から試着中です。保存には「書き出し」を使ってください。",5400);
  }
  play(live);persist();refresh();requestAnimationFrame(animate);
})();
