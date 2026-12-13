"""Exercise the registered face switches in the actual, offline Mio renderer."""
import json
from math import prod

from playwright.sync_api import sync_playwright

from artwork import WORK, QA


# Every choice that changes a facial feature or the hair across the eyes.
# Rear hair and outfits are behind the face, and rotate between cases.
SWITCHES = ["eyeR", "eyeL", "iris", "brow", "mouth", "blush", "skin", "glasses", "chain", "fringe"]


SETUP = r"""async keys => {
  const d=Mio.data, actor=new Mio.Actor(), m=Mio.blank(), c=m.choice;
  await Promise.all(d.atlases.map((_,i)=>actor.load(i)));
  const canvas=document.createElement("canvas");
  canvas.width=128; canvas.height=112;
  const ctx=canvas.getContext("2d",{willReadFrequently:true});
  // Half-scale face crop. Force canvas readback at the bridge on every draw.
  const opt={live:false,quality:"low",camera:{mode:"face",zoom:723/224,y:-16}};
  const choices=keys.map(k=>Object.keys(d.options[k]));
  const hair=Object.keys(d.options.hair), costumes=Object.values(d.outfits);
  const groups=new Set(["face","brows","eyeR","eyeL","mouth","glasses","fringe"]);
  const ids=new Set(), expected=[];
  function fail(reason) { throw new Error(reason+" "+JSON.stringify(c)); }
  window.drawCases=(start,end)=>{
    for(let n=start;n<end;n++) {
      let q=n;
      for(let i=0;i<keys.length;i++) {
        c[keys[i]]=choices[i][q%choices[i].length];
        q=Math.floor(q/choices[i].length);
      }
      c.hair=hair[n%hair.length];
      Object.assign(c,costumes[n%costumes.length].set);
      if (!actor.draw(canvas,m,opt) || ctx.getImageData(64,56,1,1).data[3]!==255) fail("empty face");
      const skin=c.skin==="normal" ? "" : "_"+c.skin;
      ids.clear();
      for (const {p,opacity,matrix} of actor.frames) {
        if (!groups.has(p.group)) continue;
        if (opacity!==1 || matrix.some((v,i)=>v!==Number(i===0 || i===3))) fail(p.id+" drift");
        ids.add(p.id);
      }
      expected.length=0;
      expected.push("face"+skin,"nose"+skin,"mouth_"+c.mouth,"hairCrown","cheekHairR","cheekHairL");
      const bangs=c.fringe==="straight"?"straight":"forelock";
      expected.push(bangs+"C");
      for(const side of ["R","L"]) {
        expected.push("brow"+side+"_"+c.brow,bangs+side);
        if (c.hair!=="bob") expected.push("sideHair"+side);
        if (c.blush==="yes") expected.push("cheek"+side);
        const lid=c["eye"+side], id="eye"+side+"_"+lid;
        if (["closed","wink","happy"].includes(lid)) expected.push(id);
        else expected.push(id+"_white",id+(c.iris==="blue"?"_blue":"_iris"),id+"_shine",id+"_lash");
      }
      if (c.glasses==="silver") expected.push("rimR","rimBridge","rimL");
      else if(c.glasses!=="none") expected.push("eyewear_"+c.glasses);
      if (c.chain==="yes" && c.glasses!=="none") expected.push("chain");
      if (ids.size!==expected.length || expected.some(id=>!ids.has(id))) fail("wrong layer set");
    }
    return end-start;
  };
  return choices.map(v=>v.length);
}"""


def run():
    spec = json.loads((WORK/"rig.json").read_text())
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome",headless=True)
        try:
            page = browser.new_page()
            errors = []
            page.on("pageerror", lambda exc: errors.append(str(exc)))
            page.context.set_offline(True)
            page.goto((WORK/"output/Mio.html").as_uri())
            page.wait_for_function("window.Mio && document.querySelector('#loader').hidden")
            page.locator("#play").click()
            counts = page.evaluate(SETUP, SWITCHES)
            assert counts == [len(spec["options"][k]) for k in SWITCHES]
            total = prod(counts)
            drawn = 0
            while drawn < total:
                end = min(total, drawn+8192)
                done = page.evaluate("([start,end]) => drawCases(start,end)", [drawn,end])
                assert done == end-drawn
                drawn = end
                if drawn % 65536 == 0 or drawn == total:
                    print("Face renders", drawn, "/", total, flush=True)
            assert not errors, errors
            report = dict(switches=dict(zip(SWITCHES,counts)),frames=drawn)
            (QA/"face-checks.json").write_text(json.dumps(report,indent=2)+"\n")
            print("PASS",report,flush=True)
        finally:
            browser.close()


if __name__ == "__main__":
    run()
