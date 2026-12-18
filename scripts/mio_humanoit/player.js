import {T,group,clamp,mix,disposeTree,ink,jewel} from "./mesh.js";
import {createCharacter} from "./character.js";
import {createStatue} from "./statue.js";
import {statueBytes} from "./sculpt-data.js";
import {handView} from "./hand-view.js";
import {finishing} from "./finish.js";
import {softwareGL,simpleGrids} from "./detail.js";
import {meshBand} from "./hair.js";

function observatory(scene) {
  const halo=group(scene,"Star chart",0,5,-270);
  const brass=ink("#f9db9e",{transparent:true,opacity:.78,depthWrite:false});
  const ice=ink("#abf5f2",{transparent:true,opacity:.55,depthWrite:false});
  meshBand(halo,"Meridian",171,.85,brass);
  meshBand(halo,"Azimuth",148,.54,ice);
  for(let i=0;i<24;i++){
    const a=i*Math.PI/12,x=171*Math.cos(a),y=171*Math.sin(a);
    const star=jewel(halo,"Star",i%3?ice:brass,[x,y,0],i%3?[3.5,1.2,1.3]:[9.4,3.8,2.2]);
    star.rotation.z=a;
  }
  return halo;
}

export function lighting(scene,shadows=false){
  const lights=[[0xfff7f0,1.93,-.63,.77,1.32],[0xebedff,.73,.82,.14,.92],
    [0xb3ceff,3.56,.53,.41,-.8],[0xf8ebff,1.9,-.75,.24,-.68]];
  scene.add(new T.HemisphereLight(0xf4f0ff,0xffe4df,1.32));
  for(const [k,[c,i,x,y,z]] of lights.entries()) {
    const l=new T.DirectionalLight(c,i);l.position.set(x,y,z);scene.add(l);
    if(shadows&&k===0){
      l.position.multiplyScalar(1032);l.position.y-=207;
      l.target.position.set(0,-207,0);scene.add(l.target);
      l.castShadow=true;l.shadow.intensity=.61;
      l.shadow.mapSize.set(1024,1024);
      Object.assign(l.shadow.camera,{left:-484,right:484,top:484,bottom:-484,near:520,far:2700});
      l.shadow.camera.updateProjectionMatrix();l.shadow.radius=3.1;
      l.shadow.bias=-.00128;l.shadow.normalBias=1.48;
    }
  }
}

export async function createPlayer(canvas,report) {
  const scene=new T.Scene();
  const camera=new T.OrthographicCamera(-240,240,320,-320,1,6000);
  const renderer=new T.WebGLRenderer({canvas,antialias:true,alpha:true,powerPreference:"low-power"});
  renderer.setClearColor(0,0);
  const simplified=softwareGL(renderer.getContext());
  renderer.shadowMap.enabled=!simplified;renderer.shadowMap.type=T.PCFShadowMap;
  lighting(scene,!simplified);
  const halo=observatory(scene);
  const finish=finishing(renderer,simplified);
  let lost=false,disposed=false,character=null,statue=null,hands=null,framing=null;
  function fallback(e) {
    e.preventDefault();lost=true;report("lost");
  }
  function restore() {
    if(disposed)return;
    lost=false;report("restoring");
  }
  canvas.addEventListener("webglcontextlost",fallback);
  canvas.addEventListener("webglcontextrestored",restore);
  function dispose(){
    disposed=true;
    canvas.removeEventListener("webglcontextlost",fallback);
    canvas.removeEventListener("webglcontextrestored",restore);
    hands?.dispose();
    finish.dispose();
    disposeTree(scene);
    renderer.dispose();
  }
  try {
    const bytes=await statueBytes();
    character=await createCharacter(scene);
    if(bytes){
      statue=await createStatue(scene,bytes);
      hands=handView(statue);
    }
    if(simplified)simpleGrids(character.root);
    character.root.traverse(o=>{
      if(!o.isMesh||o.material.transparent||o.material.isMeshBasicMaterial)return;
      o.receiveShadow=true;
      o.castShadow=!["Loose silver fibres","Ear fluff","Iris L","Iris R"].includes(o.name);
    });
  } catch(err) {dispose();throw err;}
  let frame=0;
  function draw(dt,options) {
    if(lost||disposed||renderer.getContext().isContextLost())return null;
    const W=canvas.clientWidth,H=canvas.clientHeight;
    if(W<3||H<3)return null;
    const screenScale=simplified?Math.min(1,600/Math.max(W,H)):Math.max(W<530?1.68:1,window.devicePixelRatio||1);
    const ratio=clamp(options.resolution||screenScale,.25,2);
    const w=Math.round(W*ratio),h=Math.round(H*ratio);
    if(w!==canvas.width||h!==canvas.height)renderer.setSize(w,h,false);
    const sculpt=!!statue&&(!options.outfit||options.outfit==="sculpt");
    const side=sculpt&&["R","L"].includes(options.study)?options.study:null;
    character.root.visible=!sculpt;
    if(statue){
      statue.root.visible=sculpt;
      hands.inspect(side,options.tint!==false);
    }
    const posing=side?{fingers:options.fingers,reduced:true,gesture:"auto",turn:0}:options;
    const stats=(sculpt?statue:character).pose(dt,posing);
    const {gestures:g}=stats;
    const zoom=options.view||"portrait";
    const gesture=Math.max(g.wave,g.welcome,g.cast);
    // Framing follows the farthest moving hand while keeping the head clear.
    const face=zoom==="face",full=zoom==="full",badge=zoom==="badge";
    const width=sculpt?(side?133:badge?356:full?855:face?369:617+36*gesture):
       (badge?294:full?1090:mix(face?274:454,734,gesture)+92*g.welcome+97*g.cast);
    const minH=sculpt?(side?203:badge?370:full?1800:face?537:982):(badge?303:full?1788:face?352:626);
    const height=options.framing?.height??Math.max(minH,width*h/w);
    const y=options.framing?.y??(sculpt?(badge?1:full?-646:221-height*.5+Math.max(0,height-(face?571:1020))*.28):
      (badge?32:full?-643:199-height*.5+Math.max(0,height-(face?405:890))*.21));
    const x=options.framing?.x??(sculpt?((full?-38:0)*Math.cos(options.turn||0)+(face?21:0)*Math.sin(options.turn||0)):
      (badge||full)?0:(-62*g.wave+113*g.welcome)*Math.cos(options.turn||0));
    const rate=!framing||framing.side!==side||framing.sculpt!==sculpt||options.reduced||options.snap||options.framing?1:1-Math.exp(-dt*11);
    framing={x:mix(framing?.x??x,x,rate),h:mix(framing?.h??height,height,rate),y:mix(framing?.y??y,y,rate),side,sculpt};
    if(side)hands.aim(camera,side,options.angle||0);
    else {
      camera.up.set(0,1,0);camera.rotation.set(0,0,0);
      camera.position.set(framing.x,framing.y,2400);
    }
    camera.top=framing.h/2;camera.bottom=-camera.top;
    camera.right=framing.h*.5*w/h;camera.left=-camera.right;
    camera.updateProjectionMatrix();
    halo.visible=!options.clean&&!badge&&!sculpt;
    halo.rotation.z=.071*stats.time;
    finish.draw(scene,camera,w,h,simplified?0:(options.contact??(sculpt?.69:.88)));
    if(!renderer.info.render.calls||!renderer.info.render.triangles)throw Error("empty scene");
    frame++;
    return {...stats,frame,simplified,study:side,triangles:renderer.info.render.triangles,calls:renderer.info.render.calls,
      camera:[framing.h,framing.y],lost};
  }
  // This hook is scoped to local exports. It never receives dialogue or audio.
  return {draw,dispose,character,statue,renderer};
}
