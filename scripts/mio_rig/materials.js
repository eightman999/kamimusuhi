/* Portable editor only. Build a new local document, never write back to the source. */
(() => {
  "use strict";
  const bundle=window.MIO_BUNDLE;
  const spec=window.MIO_DATA;
  const custom=bundle.custom || {};
  window.MIO_FILES={...bundle.files};
  for (const p of spec.parts) {
    if (!Object.hasOwn(custom,p.id)) continue;
    const key=p.id+".png";
    window.MIO_FILES[key]=custom[p.id];
    p.tile=[spec.atlases.length,0,0];
    spec.atlases.push({file:key,width:p.w,height:p.h});
  }

  async function checkedImage(file,p) {
    if (file.size<33 || file.size>p.w*p.h*10+1024*1024)
      throw new Error("PNG の容量を確認してください");
    const header=new DataView(await file.slice(0,26).arrayBuffer());
    if (header.getUint32(0)!==0x89504e47 || header.getUint32(4)!==0x0d0a1a0a ||
        header.getUint32(12)!==0x49484452 || header.getUint8(25)!==6)
      throw new Error("RGBA の PNG を指定してください");
    if (header.getUint32(16)!==p.w || header.getUint32(20)!==p.h)
      throw new Error(p.w+" × "+p.h+" px の画像を指定してください");
    const raw=await createImageBitmap(new Blob([file],{type:"image/png"}));
    const src=document.createElement("canvas");
    src.width=p.w;src.height=p.h;
    const ctx=src.getContext("2d",{willReadFrequently:true});
    ctx.drawImage(raw,0,0);
    raw.close();
    const rgba=ctx.getImageData(0,0,p.w,p.h).data;
    let clear=0,painted=0,solid=0;
    for (let i=3;i<rgba.length;i+=4) {
      if (rgba[i]===0) clear++;
      if (rgba[i]===255) solid++;
      if (rgba[i]>0) painted++;
    }
    if (!painted) throw new Error("画像がすべて透明です");
    if (p.id==="stage_lake" ? solid!==p.w*p.h : !clear)
      throw new Error(p.id==="stage_lake"?"湖の背景には不透明な画像を使ってください":"背景が透過された画像を使ってください");
    // Flatten the chosen frame to a PNG, carrying no source path or metadata.
    return src.toDataURL("image/png");
  }

  function rebuild(model,updates) {
    const copy={...bundle,custom:updates,seed:Mio.validate(model),
      identity:crypto.getRandomValues(new Uint32Array(3)).join("-")};
    const shell=new TextDecoder().decode(Uint8Array.from(atob(bundle.shell),c=>c.charCodeAt(0)));
    const fragments=shell.split("<"+"!--MIO_ASSETS-->");
    if (fragments.length!==2) throw new Error("スタジオのテンプレートを確認できません");
    const body=JSON.stringify(copy).replaceAll("<","\\u003c");
    return new Blob([fragments[0],"<script>window.MIO_BUNDLE=",body,";</scr"+"ipt>",fragments[1]],
      {type:"text/html;charset=utf-8"});
  }

  window.mioMaterials=async function({actor,p,model,modal,tag,button,download}) {
    const box=modal("素材の差し替え");
    box.append(tag("h3","",p.label),tag("p","hint",p.id+".png　"+p.w+" × "+p.h+" px　RGBA"));
    const view=tag("div","material-pair");
    const result=tag("p","hint","");
    result.id="materialResult";result.setAttribute("role","status");
    const before=tag("canvas"),after=tag("img");
    const tile=(img,label)=>{
      const wrap=tag("div");
      wrap.append(img,tag("small","",label));view.append(wrap);
    };
    after.hidden=true;after.alt="読み込んだ画像";
    tile(before,"現在の素材");tile(after,"差し替え後");
    box.append(view);
    const file=tag("input");
    file.type="file";file.multiple=true;file.id="replacement";file.accept="image/png";file.hidden=true;
    const get=button("素材 PNG を保存",()=>before.toBlob(blob=>download(blob,p.id+".png")),"textbtn");
    const load=button("PNG を選択",()=>file.click(),"textbtn","folder");
    const row=tag("div","row");
    row.append(get,load,file);
    const make=button("新しいスタジオを保存",()=>{
      try {
        download(rebuild(model,{...custom,...changes}),"Mio-custom.html");
        result.textContent="Mio-custom.html を開いて、差し替えた姿を確認できます。";
      } catch (err) {result.textContent=err.message;}
    },"textbtn accent","download");
    get.id="getMaterial";make.id="makeStudio";
    make.disabled=get.disabled=true;
    let changes={};
    box.append(row,tag("p","hint","同じ寸法の透過 PNG を選んでください。1枚ならこのパーツに、複数なら parts フォルダと同名のパーツに適用します。湖だけは不透明な RGBA 画像を使います。"),
      make,result,tag("p","hint","元のファイルは残ります。新しい HTML には現在の組み合わせと変更後の画像を含めます。選択ボタンの見本は標準のままです。"));
    file.onchange=async ()=>{
      const inputs=[...file.files];
      file.value="";
      if (!inputs.length) return;
      make.disabled=load.disabled=true;
      after.hidden=true;
      changes={};
      try {
        for (const f of inputs) {
          const item=inputs.length===1?p:Mio.parts.get(f.name.replace(/\.png$/i,""));
          if (!item || Object.hasOwn(changes,item.id)) throw new Error("名前が不明または重複しています");
          result.textContent="確認中　"+item.id;
          try {changes[item.id]=await checkedImage(f,item);}
          catch(err){throw new Error(item.id+"　"+err.message);}
        }
        const sample=changes[p.id]||Object.values(changes)[0];
        after.src=sample;after.hidden=false;
        result.textContent=inputs.length+" 枚の素材を確認しました。"+(inputs.length>1?"右は差し替える素材の一例です。":"");
        make.disabled=false;
      } catch(err) {result.textContent=err.message;}
      finally {load.disabled=false;}
    };
    const [i,x,y]=p.tile;
    before.width=p.w;before.height=p.h;
    try {
      const src=await actor.load(i);
      before.getContext("2d").drawImage(src,x,y,p.w,p.h,0,0,p.w,p.h);
      get.disabled=false;
    } catch(err) {result.textContent=err.message;}
  };
})();
