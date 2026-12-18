import {TAU,smooth,group,patch,thread,oval,metal,ink,satin,jewel} from "./mesh.js";

// High, shallow under-rims let the eye and eyelid move unobstructed.
export function eyeglasses(head) {
  const frames=group(head,"Glasses"),round=group(frames,"Gold frames");
  const silver=group(frames,"Silver frames"),visor=group(frames,"Visor");
  const gold=metal("#ffd091"),aqua=ink("#3af3f0");
  const steel=metal("#cec0c2"),enamel=satin("#4a414b");
  const wire=metal("#b8a7ac"),highlight=ink("#efe2dd");
  const coating=ink("#dbeaff",{transparent:true,opacity:.014,depthWrite:false});
  for(const s of [-1,1]){
    const lens=(a,r)=>{
      const h=Math.cos(a)*r,v=Math.sin(a)*r;
      const x=s*(34.68+25.12*h);
      return [x,-16.88+v*(v>0?6.41:10.37)+.78*h+1.61*h*h,87.5-.00365*x*x+.82*(1-r*r)];
    };
    patch(silver,"Lens",coating,48,9,(u,v)=>lens(TAU*u,v));
    const path=(a,b)=>Array.from({length:27},(_,i)=>lens(a+(b-a)*i/26,1));
    thread(silver,"Silver lower rim",wire,path(.14,-Math.PI-.16),.78,48,7);
    thread(silver,"Polish",highlight,path(-.17,-Math.PI+.04).map(([x,y,z])=>[x,y+.11,z+.608]),.197,38,5);
    // The top of the half-rim lens is unframed across the pupils.
    thread(silver,"Bridge",wire,[[0,-12.51,88.2],[s*4,-12.83,88.04],[s*9.79,-15.82,87.16]],.81,16);
    thread(silver,"Glint",highlight,[[0,-12.31,88.96],[s*4,-12.67,88.85],[s*9.79,-15.68,87.93]],.224,12,5);
    thread(silver,"Pad arm",steel,[[s*9.77,-15.65,87],[s*8.9,-16.1,84],[s*7.9,-19.42,79.6]],.42,10);
    oval(silver,"Nose pad",steel,[s*7.8,-19.4,80.7],[.86,2.45,1.8]);
    for(const a of [0,Math.PI]){
      const [x,y,z]=lens(a,.96);
      oval(silver,"Lens mount",steel,[x,y,z],[1.28,1.18,1.16]);
      oval(silver,"Screw",wire,[x,y,z+1.04],[.57,.57,.43]);
    }
    thread(silver,"Connector",wire,[[s*59.8,-14.5,74.54],[s*61,-15,74],[s*62,-16.8,74]],.82,12);
    const circle=Array.from({length:41},(_,i)=>{
      const a=i/40*TAU,x=s*(34+25.6*Math.cos(a));
      return [x,-10+23*Math.sin(a)+1.5*Math.cos(a),94-.004*x*x];
    });
    thread(round,"Round rim",gold,circle,1.08,48,8);
    thread(round,"Bridge",gold,[[0,-6,95],[s*4,-6.4,95],[s*9,-10,94]],1.09,9);
    thread(round,"Connector",gold,[[s*58,-10,80.6],[s*60,-11,80],[s*62,-17,74]],1.2,12);
    thread(frames,"Temple",enamel,[[s*62,-17,74],[s*73,-13,50],[s*77,-6,11],[s*76,-3,-8],[s*75,-14,-24]],
      u=>.94+.48*smooth(.47,.63,u),32);
    oval(frames,"Hinge",steel,[s*62,-17,74],[1.35,1.24,2.41]);
  }
  const chain=group(frames,"Spectacle chain",-60.55,-17.6,75.9);
  const rope=[[-.15,0,.22],[1.6,-8,1.86],[1.79,-18,3.36],[.27,-25,3.54],[-1.37,-34,3.46]];
  thread(chain,"Fine silver chain",wire,rope,.433,36);
  for(const p of [rope[1],rope[3],rope.at(-1)])oval(chain,"Pearl",steel,p,[1.15,1.41,1.15]);
  jewel(chain,"Crystal",metal("#76d4db"),[-1.39,-38.77,3.56],[2.55,4.44,2.55]);
  const lens=ink("#0dd9de",{transparent:true,opacity:.23,depthWrite:false});
  patch(visor,"Overlay",lens,36,10,(u,v)=>{
    const x=(u-.5)*137;
    return [x,-29+v*37+Math.abs(x)*.084,96-.0037*x*x];
  });
  for(const y of [-29,8]){
    const line=Array.from({length:23},(_,i)=>{
      const x=(i-11)*6.2;
      return [x,y+Math.abs(x)*.084,96-.0037*x*x];
    });
    thread(visor,"Luminescent rim",aqua,line,1.2,36);
  }
  return (enabled,lift,eyewear,style,time)=>{
    round.visible=eyewear==="round_gold";
    visor.visible=eyewear==="cyber_visor";
    silver.visible=!round.visible&&!visor.visible;
    chain.visible=!!style.chain&&!visor.visible;
    chain.position.y=round.visible?-12.3:-17.6;
    chain.rotation.z=-head.parent.rotation.z+.06*Math.sin(time*1.81)+.08*lift;
    frames.visible=enabled;frames.position.y=lift*5;
  };
}
