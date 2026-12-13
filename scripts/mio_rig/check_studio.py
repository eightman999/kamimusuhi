"""Chrome smoke for the standalone editor and the dashboard with offline fixtures."""
from pathlib import Path
import argparse
import json
from urllib.parse import urlparse

import numpy as np
from PIL import Image, ImageChops
from playwright.sync_api import sync_playwright
from psd_tools import PSDImage

from artwork import W,H,WORK,QA,DASH,OUT,active


def inspect(page,label):
    rects=page.evaluate("""() => {
        const wh=Array.from(document.querySelectorAll('header,main,#stage,#inspector,#panel,nav,.foot,.actions'))
          .filter(e=>e.offsetWidth && e.scrollWidth-e.clientWidth>2)
          .map(e=>[e.id||e.className,e.scrollWidth,e.clientWidth]);
        return wh;
    }""")
    print(label,'overflow',rects,flush=True)
    page.screenshot(path=QA/(label+".png"))
    assert not rects,rects


def loaded(page):
    page.wait_for_function("""() => document.querySelector('#loader').hidden &&
      document.querySelector('#preview').getContext('2d').getImageData(1,1,1,1).data[3] > 0""")
    page.wait_for_timeout(200)


def editor(browser,mobile=False,standalone=False):
    size=(390,844) if mobile else (1440,928)
    context=browser.new_context(viewport=dict(zip(("width","height"),size)),accept_downloads=True)
    page=context.new_page()
    errors=[]
    page.set_default_timeout(20000)
    page.on("pageerror",lambda x:(errors.append(str(x)),print("ERROR",x,flush=True)))
    seen=[]
    def serve(route):
        path=urlparse(route.request.url).path
        if path.startswith("/assets/mio/") and (OUT/Path(path).name).is_file():
            seen.append(Path(path).name)
            route.fulfill(path=OUT/Path(path).name)
        else:
            route.abort()
    if standalone:
        page.context.set_offline(True)
        page.goto((WORK/"output/Mio.html").as_uri(),timeout=30000)
    else:
        page.route("**/*",serve)
        page.goto("http://127.0.0.1/assets/mio/studio.html")
    loaded(page)
    inspect(page,"studio-"+("offline" if standalone else "phone" if mobile else "desktop"))
    print("assets",seen,flush=True)
    page.locator("#play").click()
    for tab in ("pose","outfit","style","layers"):
        page.locator('[data-tab="'+tab+'"]').click()
        if tab=="outfit":
            page.locator('[data-key="outfits"][data-val="school"]').click()
            page.wait_for_timeout(470)
        if tab=="style":
            page.locator('[data-key="hair"][data-val="twin"]').click()
            page.wait_for_timeout(350)
        if tab=="pose":
            page.locator('[data-key="armR"][data-val="wave"]').click()
            page.wait_for_timeout(470)
        if tab=="layers":
            page.locator("#bones").click()
        inspect(page,"studio-"+tab+("-phone" if mobile else ""))
    page.locator("#library").click()
    page.wait_for_function("document.querySelectorAll('.library-tile').length===20")
    page.locator("#allParts").fill("左腕 ピース 褐色")
    page.locator('[data-activate="bareHand_L_peace_deep"]').wait_for()
    page.wait_for_timeout(360)
    inspect(page,"studio-library"+("-phone" if mobile else ""))
    page.locator('[data-activate="bareHand_L_peace_deep"]').click()
    assert page.locator('[data-part="bareHand_L_peace_deep"]').get_attribute("aria-pressed")=="true"
    page.locator("#undo").click()
    assert not page.locator('[data-part="bareHand_L_peace_deep"]').count()
    if standalone:
        verify_files(page)
        combinations(page)
        face_motion(page)
    assert not errors,errors
    context.close()



def download(page,kind):
    with page.expect_download(timeout=30000) as captured:
        page.locator('[data-save="'+kind+'"]').click()
    item=captured.value
    assert not item.failure()
    dest=QA/("saved-"+item.suggested_filename)
    item.save_as(dest)
    print("download",kind,dest.stat().st_size,flush=True)
    return dest


def combinations(page):
    # Try every wardrobe, eye, pose, skin and accessory value against a real canvas.
    result=page.evaluate("""async () => {
      const actor=new Mio.Actor(), d=Mio.data, config=Mio.blank();
      const canvas=document.createElement("canvas");canvas.width=288;canvas.height=384;
      const ctx=canvas.getContext("2d",{willReadFrequently:true});
      const seen=new Set(), failures=[], hashes={};
      for (const [key,opts] of Object.entries(d.options)) {
        hashes[key]=[];
        for (const value of Object.keys(opts)) {
          const m=Mio.blank();
          Mio.setChoice(m,key,value);
          await actor.ensure(m);
          const drawn=actor.draw(canvas,m,{live:true,time:1.3,x:.55,y:.26,camera:{mode:"paper"}});
          if (!drawn || !ctx.getImageData(146,55,1,1).data[3]) failures.push(key+"-"+value);
          for (const layer of actor.frames) {
            seen.add(layer.p.id);
            if (!layer.matrix.every(Number.isFinite)) failures.push(layer.p.id);
          }
          const px=ctx.getImageData(0,0,288,384).data;
          let h=0;for (let i=0;i<px.length;i++) h=(Math.imul(31,h)+px[i])|0;
          hashes[key].push(h);
        }
      }
      const direct=seen.size;
      for (const p of d.parts) {
        if (seen.has(p.id)) continue;
        const m=Mio.blank();
        Mio.activate(m,p);
        await actor.ensure(m);
        const drawn=actor.draw(canvas,m,{live:false,camera:{mode:"paper"}});
        if (!drawn || !actor.frames.find(({p:part})=>part.id===p.id)) failures.push(p.id);
        for (const l of actor.frames) seen.add(l.p.id);
      }
      for (const p of d.parts) {
        const m=Mio.blank();m.choice.armR=m.choice.armL="heart";
        m.parts[p.id]={hidden:true,opacity:0};m.joints[p.bone]={hidden:true};
        Mio.activate(m,p);Mio.validate(m);
        if (!actor.frame(m,{live:false}).layers.some(l=>l.p.id===p.id && l.opacity>0)) failures.push("select-"+p.id);
      }
      const trials=Object.values(window.MIO_TRIALS);
      for (const spec of trials) {
        const m=Mio.tryOn(spec);
        Mio.validate(m); await actor.ensure(m);
        if (!Object.entries(spec.choice).every(([k,v])=>m.choice[k]===v)
          || !actor.draw(canvas,m,{live:false,camera:{mode:spec.camera}})) failures.push(spec);
      }
      const dynamic=new Set();
      await actor.ensure(config);
      for (const time of [0,1,2.41,4.1,5.7]) {
        actor.draw(canvas,config,{live:true,time});
        dynamic.add(canvas.toDataURL().slice(-2000));
      }
      // Check the moving shoulder joins in torso space with the front hand,
      // hair and backdrop stripped away. A hand must never conceal a hole.
      const patch=document.createElement("canvas");
      patch.width=448;patch.height=68;
      const surface=patch.getContext("2d",{willReadFrequently:true});
      let shoulders=0, cuffs=0, otherCuffs=0, wrists=0;
      for (const style of Object.keys(d.outfits)) {
        const m=Mio.blank();
        Mio.preset(m,"outfits",style);
        for (const pose of Object.keys(d.options.armR)) {
          m.choice.armR=m.choice.armL=pose;
          await actor.ensure(m);
          for (const time of [0,1,3,5.7,7.1]) {
            const frame=actor.frame(m,{live:true,time,x:Math.cos(time),y:Math.sin(time)});
            const cam=new DOMMatrix().translate(224-d.origin[0]-552,34-d.origin[1]-580)
              .multiply(new DOMMatrix(frame.joints.world.body).inverse());
            const matrix=[cam.a,cam.b,cam.c,cam.d,cam.e,cam.f];
            surface.resetTransform();
            surface.clearRect(0,0,448,68);
            for (const layer of frame.layers) {
              const p=layer.p;
              if (["top","skin","waistSkin"].includes(p.group) || p.bone.startsWith("upper"))
                actor.paint(surface,layer,matrix);
            }
            for (const sign of [-1,1]) {
              const px=surface.getImageData(224+sign*173-14,20,28,28).data;
              if (px.some((v,i)=>i%4===3 && v<215)) failures.push([style,pose,sign,time]);
              shoulders++;
              if (style==="off") {
                const parts=frame.layers.filter(l=>l.p.bone==="upper"+(sign<0?"R":"L"));
                const groups=parts.map(l=>l.p.group).join("/");
                if (groups!=="sleeveBack/armRoot/sleeveShade/sleeveFront/shoulderBand" ||
                    parts.some(l=>l.matrix.some((v,k)=>Math.abs(v-parts[1].matrix[k])>.0001)))
                  failures.push(["cuff",pose,sign,time,groups]);
                cuffs++;
              } else if (style!=="aqua") {
                const arm=sign<0?"R":"L", suffix="_"+arm+"_"+pose;
                const cloth=m.choice.sleeve, robe=["black","indigo","crimson"].includes(cloth);
                const ids=["lining_"+cloth+suffix,"shade_"+(robe?"robe":cloth)+suffix,
                  (robe && pose!=="rest"?"cuff_":"cap_")+cloth+suffix];
                if (robe) ids.push("piping_"+cloth+suffix);
                const parts=frame.layers.filter(l=>ids.includes(l.p.id));
                if (parts.length!==ids.length || parts.some(l=>l.matrix.some((v,k)=>
                      Math.abs(v-frame.joints.world["upper"+arm][k])>.0001)))
                  failures.push(["sleeve",style,pose,arm,time]);
                otherCuffs++;
                if (robe && ["wave","peace","point","heart"].includes(pose)) {
                  const layer=frame.layers.find(l=>l.p.id==="innerWrist"+suffix);
                  if (!layer || layer.matrix.some((v,k)=>Math.abs(v-frame.joints.world["elbow"+arm][k])>.0001))
                    failures.push(["wrist",style,pose,arm,time]);
                  wrists++;
                }
              }
            }
          }
        }
      }
      return {failures,shoulders,cuffs,otherCuffs,wrists,trials:trials.length,states:Object.values(hashes).flat().length,
        aliases:Object.keys(hashes).filter(k=>new Set(hashes[k]).size!==hashes[k].length),
        direct,seen:seen.size,total:d.parts.length,dynamic:dynamic.size};
    }""")
    print("Canvas",result,flush=True)
    assert result["shoulders"]==9*7*5*2 and result["cuffs"]==7*5*2
    assert result["otherCuffs"]==7*7*5*2 and result["wrists"]==3*4*5*2
    assert result["trials"]==135 and result["seen"]==result["total"] and not result["failures"] and not result["aliases"] and result["dynamic"]>1


def face_motion(page):
    """Measure the moving eyes after undoing only the parent head transform."""
    report=page.evaluate("""async () => {
      const m=Mio.blank(), actor=new Mio.Actor(), d=Mio.data;
      await actor.ensure(m);
      const patch=document.createElement("canvas");
      patch.width=240; patch.height=72;
      const ctx=patch.getContext("2d",{willReadFrequently:true});
      function matte(layer,camera) {
        ctx.resetTransform();
        ctx.clearRect(0,0,patch.width,patch.height);
        actor.paint(ctx,layer,camera);
        return ctx.getImageData(0,0,patch.width,patch.height).data;
      }
      let eyes=0, leaked=0, blinks=0;
      for (const iris of Object.keys(d.options.iris)) {
        m.choice.iris=iris;
        for (const lid of ["open","wide","jito","sleepy"]) {
          m.choice.eyeR=m.choice.eyeL=lid;
          for (const x of [-1,0,1]) for (const y of [-1,0,1]) for (const blink of [0,.4,.8]) {
            m.motion.tilt=x*12;
            const f=actor.frame(m,{time:.63,x,y,blink});
            const cam=new DOMMatrix().translate(-d.origin[0]-432,-d.origin[1]-282)
              .multiply(new DOMMatrix(f.joints.world.head).inverse());
            const matrix=[cam.a,cam.b,cam.c,cam.d,cam.e,cam.f];
            for (const side of ["eyeR","eyeL"]) {
              const [white,pupil,shine,lash]=f.layers.filter(l=>l.p.group===side).map(l=>matte(l,matrix));
              let visible=0;
              for (let i=3;i<white.length;i+=4) {
                if (pupil[i]>160 && lash[i]<96) visible++;
                if (Math.max(pupil[i],shine[i])>160 && white[i]<32 && lash[i]<96) leaked++;
              }
              if (!visible) throw Error("Missing pupil "+side+" "+lid);
              eyes++;
            }
          }
        }
      }
      const closed=lid=>["closed","wink","happy"].includes(lid)?lid:"closed";
      const vowels=new Set();
      for (const r of Object.keys(d.options.eyeR)) for (const l of Object.keys(d.options.eyeL)) {
        m.choice.eyeR=r; m.choice.eyeL=l;
        for (let i=0;i<16;i++) {
          const f=actor.frame(m,{time:(i+.5)/7.5,blink:1,speech:true,x:1,y:-1,gesture:"glasses"});
          for (const [unit,lid] of [["eyeR",r],["eyeL",l]]) {
            const lines=f.layers.filter(p=>p.p.group===unit);
            if (lines.length!==1 || lines[0].p.id!==unit+"_"+closed(lid)) throw Error("Bad blink "+unit);
          }
          const mouth=f.layers.find(l=>l.p.group==="mouth");
          if (mouth.matrix.some((v,i)=>v!==f.joints.world.head[i])) throw Error("Mouth drift");
          vowels.add(mouth.p.id);
          blinks++;
        }
      }
      return {eyes,leaked,blinks,vowels:vowels.size};
    }""")
    print("Face motion",report,flush=True)
    assert report==dict(eyes=432,leaked=0,blinks=784,vowels=6), report


def materials(page):
    # Replace one gemstone, then open the exported studio offline in a fresh tab.
    from tempfile import TemporaryDirectory
    with TemporaryDirectory(dir=QA) as work:
        work=Path(work)
        page.locator("#materials").click()
        stone=WORK/"parts/pinCrystal.png"
        original=Image.open(stone)
        page.wait_for_selector("#getMaterial:enabled")
        with page.expect_download() as saved:
            page.locator("#getMaterial").click()
        assert saved.value.suggested_filename==stone.name
        saved.value.save_as(work/"raw.png")
        assert Image.open(work/"raw.png").size==original.size
        page.locator("#replacement").set_input_files(WORK/"parts/pinGold0.png")
        page.wait_for_function("document.querySelector('#materialResult').textContent.includes('85 × 78')")
        assert page.locator("#makeStudio").is_disabled()
        opaque=work/"opaque.png"
        Image.new("RGBA",original.size,"#cceeaa").save(opaque)
        page.locator("#replacement").set_input_files(opaque)
        page.wait_for_function("document.querySelector('#materialResult').textContent.includes('透過')")
        assert page.locator("#makeStudio").is_disabled()
        tile=work/stone.name
        target=original.transpose(Image.Transpose.FLIP_LEFT_RIGHT)
        target.save(tile)
        page.locator("#replacement").set_input_files([tile,WORK/"parts/earR.png"])
        page.wait_for_selector("#makeStudio:enabled")
        inspect(page,"studio-materials")
        with page.expect_download(timeout=30000) as saved:
            page.locator("#makeStudio").click()
        saved.value.save_as(work/"Mio-custom.html")
        page.locator("#dismiss").click()
        other=page.context.new_page()
        errors=[]
        other.on("pageerror",lambda x:errors.append(str(x)))
        other.goto((work/"Mio-custom.html").as_uri())
        loaded(other)
        assert other.evaluate("Object.keys(MIO_BUNDLE.custom).sort()")==["earR","pinCrystal"]
        assert other.evaluate("MIO_BUNDLE.seed.choice.skin")=="tan"
        assert other.evaluate("Object.keys(localStorage).filter(key=>key.startsWith('mio.studio.draft.1.')).length")>=1
        other.locator('[data-tab="layers"]').click()
        other.locator('[data-part="pinCrystal"]').click()
        assert other.locator("#num-x").input_value()=="17"
        other.locator("#materials").click()
        other.wait_for_selector("#getMaterial:enabled")
        with other.expect_download() as saved:
            other.locator("#getMaterial").click()
        saved.value.save_as(work/"reopened.png")
        actual=np.asarray(Image.open(work/"reopened.png").convert("RGBa"))
        wanted=np.asarray(target.convert("RGBa"))
        assert np.mean(np.abs(actual.astype(int)-wanted))<.1
        assert not errors,errors
        other.close()
    print("PASS edited PNG + two-layer studio rebuild, bad alpha and dimensions rejected",flush=True)


def catalog(browser):
    ctx=browser.new_context(viewport={"width":1280,"height":840})
    ctx.set_offline(True)
    page=ctx.new_page()
    errors=[]
    ctx.on("page",lambda pg:pg.on("pageerror",lambda ex:errors.append(str(ex))))
    page.goto((WORK/"source/index.html").as_uri())
    assert page.locator("figure").count()==135
    page.locator("input[type=search]").fill("16_Expr_Wink")
    assert page.locator("figure:visible").count()==1
    page.locator("figure:visible a").click()
    inspect(page,"source-trial")
    with ctx.expect_page() as opened:
        page.locator("#try").click()
    trial=opened.value
    trial.wait_for_load_state()
    trial.wait_for_selector("#loader",state="hidden")
    trial.wait_for_selector('[data-key="expressions"][data-val="wink"][aria-pressed="true"]')
    trial.locator('[data-tab="outfit"]').click()
    assert trial.locator('[data-key="skin"][data-val="tan"]').get_attribute("aria-pressed")=="true"
    trial.locator('[data-key="skin"][data-val="deep"]').click()
    assert trial.evaluate("localStorage.getItem('mio.studio.draft.1')") is None
    assert not errors,errors
    print("PASS gallery -> preview with isolated draft",flush=True)
    ctx.close()


def off_look(browser):
    """Export a ready-to-use off-shoulder look from the isolated trial."""
    ctx=browser.new_context(viewport={"width":1160,"height":1020},accept_downloads=True)
    ctx.set_offline(True)
    page=ctx.new_page()
    errors=[]
    page.on("pageerror",lambda exc:errors.append(str(exc)))
    page.goto((WORK/"output/Mio.html").as_uri()+"#try=21_Torso_Off-Shoulder")
    loaded(page)
    page.wait_for_selector('[data-key="outfits"][data-val="off"][aria-pressed="true"]')
    page.locator('[data-tab="pose"]').click()
    for side,pose in (("R","down"),("L","hip")):
        page.locator(f'[data-key="arm{side}"][data-val="{pose}"]').click()
    page.wait_for_timeout(450)
    page.locator("#export").click()
    for kind,ext in (("json","json"),("live","html"),("png","png"),("psd","psd")):
        with page.expect_download(timeout=30000) as capture:
            page.locator(f'[data-save="{kind}"]').click()
        capture.value.save_as(WORK/"output"/("Mio-off."+ext))
    settings=json.loads((WORK/"output/Mio-off.json").read_text())
    wanted=dict(top="off",sleeve="bare",armR="down",armL="hip")
    assert all(settings["choice"][k]==v for k,v in wanted.items())
    spec=json.loads((WORK/"rig.json").read_text())
    expected=[p for p in spec["parts"] if p["bone"]!="stage" and active(p,settings["choice"])]
    psd=PSDImage.open(WORK/"output/Mio-off.psd")
    png=Image.open(WORK/"output/Mio-off.png")
    assert png.mode=="RGBA" and png.size==psd.size==(W,H)
    image=Image.new("RGBA",psd.size)
    for p,layer in zip(expected,psd,strict=True):
        assert layer.name==p["id"]+"  "+p["label"] and layer.offset==(p["x"],p["y"])
        image.alpha_composite(layer.topil(),layer.offset)
    for im in (image,psd.topil()):
        assert np.asarray(ImageChops.difference(im.convert("RGBa"),png.convert("RGBa"))).mean()<.13
    page.goto((WORK/"output/Mio-off.html").as_uri())
    page.keyboard.press("f")
    page.wait_for_function("""() => {
        const c=document.querySelector("#mio"), ctx=c.getContext("2d");
        return ctx.getImageData(c.width*.5,c.height*.41,1,1).data[3]>200 &&
               ctx.getImageData(1,1,1,1).data[3]===0;
    }""")
    assert page.evaluate("Mio.data.parts.filter(p=>p.group==='sleeveFront').length")==2
    page.mouse.move(890,510)
    page.wait_for_timeout(350)
    page.screenshot(path=QA/"off-live.png",omit_background=True)
    assert not errors, errors
    ctx.close()
    print("PASS off-shoulder look, alpha, live canvas, PSD/PNG, layers",len(psd),flush=True)


def verify_files(page):
    # Pause for deterministic inspection, then export the actual model via the UI.
    page.locator("#reset").click()
    page.locator("#export").click()
    live=download(page,"live")
    import shutil
    player=page.context.new_page()
    caught=[]
    player.on("pageerror",lambda exc:caught.append(str(exc)))
    player.goto(live.as_uri())
    player.wait_for_function("() => { const el=document.querySelector('#mio');return el.getContext('2d').getImageData(el.width/2,el.height*.14,1,1).data[3]>220; }")
    assert player.evaluate("document.getElementById('mio').getContext('2d').getImageData(1,1,1,1).data[3]") == 0
    player.keyboard.press("f")
    player.wait_for_timeout(160)
    player.screenshot(path=QA/"live-transparent.png",omit_background=True)
    assert not caught,caught
    player.close()
    shutil.copyfile(live,WORK/"output"/"Mio-live.html")
    original=download(page,"png")
    expected=Image.open(WORK/"output/Mio.png").convert("RGBA")
    assembled=Image.open(original)
    assert assembled.mode=="RGBA" and assembled.size==(W,H)
    # Canvas stores premultiplied alpha. Compare on both a light and a dark backing.
    for value in (0,255):
        layers=[]
        for im in (assembled,expected):
            bg=Image.new("RGB",im.size,(value,value,value))
            bg.paste(im,mask=im);layers.append(bg)
        error=np.asarray(ImageChops.difference(*layers))
        print("Mio compositing error",value,round(error.mean(),4),int(error.max()),flush=True)
        assert error.mean()<.15 and np.mean(error>8)<.0002
    stage=Image.open(download(page,"scene")).convert("RGBA")
    assert stage.size==(W,H) and stage.getchannel("A").getextrema()==(255,255)
    page.locator("#dismiss").click()
    page.locator('[data-tab="pose"]').click()
    page.locator('[data-key="armL"][data-val="heart"]').click()
    assert page.locator('[data-key="armR"][data-val="heart"]').get_attribute("aria-pressed")=="true"
    page.locator('[data-key="armR"][data-val="point"]').click()
    assert page.locator('[data-key="armL"][data-val="rest"]').get_attribute("aria-pressed")=="true"
    page.locator('[data-tab="outfit"]').click()
    page.locator('[data-key="outfits"][data-val="indigo"]').click()
    page.locator('[data-key="skin"][data-val="tan"]').click()
    page.locator('[data-tab="style"]').click()
    page.locator('[data-key="glasses"][data-val="none"]').click()
    page.locator('[data-tab="layers"]').click()
    page.locator("#filter").fill("pinCrystal")
    page.locator('[data-part="pinCrystal"]').click()
    page.locator("#num-x").fill("17")
    page.locator("#num-x").press("Enter")
    page.locator("#num-angle").fill("-6")
    page.locator("#num-angle").press("Enter")
    page.locator("#undo").click()
    assert page.locator("#num-angle").input_value()=="0"
    page.locator("#redo").click()
    assert page.locator("#num-angle").input_value()=="-6"
    page.locator("#solo").click()
    page.wait_for_timeout(250)
    assert page.evaluate("document.getElementById('preview').getContext('2d').getImageData(5,5,1,1).data[3]")==0
    page.locator("#solo").click()
    page.locator("#export").click()
    profile=download(page,"json")
    settings=json.loads(profile.read_text())
    assert settings["parts"]["pinCrystal"]=={"x":17,"angle":-6}
    assert settings["choice"]["skin"]=="tan"
    cropped=Image.open(download(page,"png")).convert("RGBA")
    psd=PSDImage.open(download(page,"psd"))
    page.locator("#dismiss").click()
    spec=json.loads((WORK/"rig.json").read_text())
    expected=[p for p in spec["parts"] if p["bone"]!="stage" and active(p,settings["choice"])]
    assert psd.size==(W,H) and len(psd)==len(expected)
    preview=psd.topil().convert("RGBA")
    reconstructed=Image.new("RGBA",psd.size)
    for p,layer in zip(expected,psd,strict=True):
        assert layer.name==p["id"]+"  "+p["label"],layer.name
        if p["id"]!="pinCrystal":
            assert layer.offset==(p["x"],p["y"]),layer.name
        img=layer.topil()
        assert img.mode=="RGBA" and img.getbbox()
        reconstructed.alpha_composite(img,layer.offset)
    for im in (reconstructed,preview):
        error=ImageChops.difference(im.convert("RGBa"),cropped.convert("RGBa"))
        assert np.asarray(error).mean()<.13
    page.locator("#reset").click()
    page.locator("#file").set_input_files(profile)
    page.wait_for_timeout(180)
    assert page.locator("#num-x").input_value()=="17"
    page.reload(timeout=30000)
    loaded(page)
    assert page.evaluate("JSON.parse(localStorage.getItem('mio.studio.draft.1')).choice.skin")=="tan"
    print("PASS editor files",len(psd),"layers and preset round trip",flush=True)
    page.locator('[data-tab="layers"]').click()
    page.locator('[data-part="pinCrystal"]').click()
    materials(page)


def dashboard(browser):
    page=browser.new_page(viewport={"width":1460,"height":940})
    page.set_default_timeout(20000)
    errors=[]
    page.on("pageerror",lambda ex:errors.append(str(ex)))
    def serve(route):
        path=urlparse(route.request.url).path
        if path=="/":
            route.fulfill(path=DASH/"index.html")
        elif path.startswith("/assets/mio/") and (OUT/Path(path).name).is_file():
            route.fulfill(path=OUT/Path(path).name)
        elif path.startswith("/assets/mio-") and (DASH/'assets'/Path(path).name).is_file():
            route.fulfill(path=DASH/"assets"/Path(path).name)
        else:
            route.fulfill(json={})
    page.route("**/*",serve)
    page.goto("http://127.0.0.1/")
    stage=page.locator("#hMioStage")
    stage.locator("#hMioEditBtn").wait_for()
    page.wait_for_selector("#hMioStage.live-art")
    page.wait_for_selector("body.mio-custom-portrait")
    assert page.evaluate("localStorage.getItem('km.mioModel')===null")
    default_icon=page.locator("#hAvatarBtn .base").evaluate("el=>getComputedStyle(el).content")
    assert "data:image/png" in default_icon
    stage.screenshot(path=QA/"resident-before.png")
    page.locator("#hAvatarBtn").screenshot(path=QA/"icon-before.png")
    page.locator("#hMioEditBtn").click()
    child=page.frame_locator("#hMioStudio iframe")
    child.locator('[data-look="school"]').wait_for()
    child.locator("#loader").wait_for(state="hidden")
    child.locator('[data-look="school"]').click()
    child.locator('[data-tab="expression"]').click()
    child.locator('[data-key="expressions"][data-val="wink"]').click()
    child.locator("#apply").click()
    page.wait_for_selector("#hMioStudio",state="hidden")
    page.wait_for_function("document.getElementById('hMioStageMode').textContent.includes('制服')")
    assert page.evaluate("JSON.parse(localStorage.getItem('km.mioModel')).choice.eyeR")=="wink"
    page.wait_for_selector("body.mio-custom-portrait")
    page.wait_for_function("initial=>getComputedStyle(document.querySelector('#hAvatarBtn .base')).content!==initial",
                           arg=default_icon)
    page.wait_for_function("""() => {
       const urls=["base","blink"].map(key=>
         getComputedStyle(document.querySelector("#hAvatarBtn ."+key)).content);
       return urls[0]!==urls[1] && urls.every(u=>u.includes('data:image/png'));
    }""")
    page.locator("#hAvatarBtn").screenshot(path=QA/"icon-after.png")
    stage.screenshot(path=QA/"resident-after.png")
    page.locator('[data-mio-mode="happy"]').click()
    page.locator('[data-mio-gesture="cast"]').click()
    page.wait_for_timeout(700)
    stage.screenshot(path=QA/"resident-gesture.png")
    page.locator('[data-mio-mode="auto"]').click()
    page.locator('[data-mio-gesture="auto"]').click()
    page.locator("#hMioWardrobeBtn").click()
    assert child.locator('[data-tab="outfit"]').get_attribute("aria-pressed")=="true"
    child.locator('[data-key="outfits"][data-val="street"]').click()
    child.locator("#close").click()
    page.reload()
    page.wait_for_function("document.getElementById('hMioStageMode').textContent.includes('制服')")
    assert page.evaluate("JSON.parse(localStorage.getItem('km.mioModel')).choice.top")=="school"
    page.locator("#hMioClassicBtn").click()
    page.wait_for_selector("#hMioStage.classic")
    assert not page.locator("body.mio-custom-portrait").count()
    page.locator("#hMioClassicBtn").click()
    page.wait_for_selector("body.mio-custom-portrait #hMioStage.live-art")
    page.locator("#hMioWardrobeBtn").click()
    child.locator('[data-key="outfits"][data-val="off"]').click()
    child.locator('[data-tab="pose"]').click()
    child.locator('[data-key="armR"][data-val="down"]').click()
    child.locator('[data-key="armL"][data-val="hip"]').click()
    child.locator("#apply").click()
    page.wait_for_selector("#hMioStudio",state="hidden")
    page.reload()
    page.wait_for_selector("body.mio-custom-portrait #hMioStage.live-art")
    page.wait_for_function("document.getElementById('hMioStageMode').textContent.includes('オフショルダー')")
    choice=page.evaluate("JSON.parse(localStorage.getItem('km.mioModel')).choice")
    assert (choice["top"],choice["sleeve"],choice["armR"],choice["armL"])==("off","bare","down","hip")
    stage.screenshot(path=QA/"resident-off.png")
    assert not errors,errors
    print("PASS resident apply -> reload, portraits, expressions, classic, dismiss, off",flush=True)
    page.close()


if __name__=="__main__":
    arg=argparse.ArgumentParser()
    arg.add_argument("--offline",action="store_true")
    a=arg.parse_args()
    with sync_playwright() as pw:
        browser=pw.chromium.launch(channel="chrome",headless=True)
        try:
            editor(browser,standalone=a.offline)
            editor(browser,mobile=True)
            dashboard(browser)
            if a.offline:
                catalog(browser)
                off_look(browser)
        finally:
            browser.close()
