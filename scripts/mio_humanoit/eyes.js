import {T,mix,smooth,clamp,bell,group,patch,ink,color} from "./mesh.js";
import {irisFibres,fibreSize} from "./humanoit/src/portrait/iris-fibres.js";

const pi=Math.PI;

// Hand placed pools of reflected colour, Humanoit radial fibres, a dark
// limbal ring and two separate speculars. Sample in the cornea's local
// coordinates. The gaze moves under the moving upper and lower lid margins.
async function iris(pattern,red) {
  const fibres=await irisFibres(pattern), W=512;
  const pixels=new Uint8Array(W*W*4);
  const top=red?[137,24,55]:[5,73,132],low=red?[255,104,121]:[26,218,252];
  const dark=red?[59,12,39]:[12,24,65], light=red?[255,203,156]:[146,255,251];
  const blend=(a,b,t)=>a.map((v,i)=>mix(v,b[i],clamp(t)));
  const ellipse=(x,y,w,h)=>smooth(1.06,.94,Math.hypot(x/w,y/h));
  for (let j=0,k=0;j<W;j++)for(let i=0;i<W;i++) {
    const x=(i/W-.5)*62/10.48,y=(j/W-.5)*62/11.41,r=Math.hypot(x,y);
    const side=smooth(1.3,2.13,Math.abs(x));
    let rgb=blend([255,252,251],[251,205,200],.71*side);
    rgb=blend(rgb,[194,159,182],.7*smooth(.09,.223,y+.11*x*x));
    if(r<1.055){
      const X=clamp(Math.floor(.5*(1+x)*fibreSize),0,fibreSize-1);
      const Y=clamp(Math.floor(.5*(1-y)*fibreSize),0,fibreSize-1);
      const idx=(X+Y*fibreSize)*4;
      const tissue=(fibres[idx]/255-.49)*.88+(fibres[idx+1]/255-.4)*.21;
      const angle=Math.atan2(x,y);
      const lines=.5+.5*Math.sin(angle*39+Math.sin(51*angle)*.62);
      let paint=blend(top,low,.583-y*.936+tissue*1.24+.136*lines);
      paint=blend(paint,light,(.44+.37*lines+tissue*2.2)*bell((r-.71)/.19,(y+.66)/.44));
      paint=blend(paint,light,.79*ellipse(x+.057,y+.788,.53,.211));
      paint=blend(paint,dark,smooth(.82,.976,r)*(.54+.46*smooth(-.53,.35,y)));
      paint=blend(paint,dark,smooth(.324,.28,Math.hypot(x,y*.811)));
      paint=blend(paint,low,.38*ellipse(x-.012,y+.277,.153,.081));
      paint=blend(paint,[36,14,44],smooth(.179,.337,y+.26*x*x)*.37);
      paint=blend(paint,red?[239,107,143]:[112,140,234],.29*ellipse(x+.26,y-.228,.81,.166));
      paint=blend(paint,light,.94*ellipse(x-.58,y+.337,.118,.091));
      paint=blend(paint,light,.88*ellipse(x+.513,y+.452,.095,.067));
      paint=blend(paint,[255,255,255],ellipse(x+.347,y-.157,.141,.168));
      paint=blend(paint,[255,250,219],ellipse(x+.46,y+.084,.057,.081));
      paint=blend(paint,[245,255,255],ellipse(x-.379,y+.219,.062,.068));
      paint=blend(paint,light,.77*ellipse(x+.44,y+.397,.072,.045));
      paint=blend(paint,[255,246,229],.897*ellipse(x-.62,y-.038,.046,.073));
      paint=blend(paint,[255,255,247],.91*ellipse(x-.196,y+.704,.093,.05));
      rgb=blend(rgb,paint,smooth(1.035,.998,r));
    }
    pixels[k++]=rgb[0];pixels[k++]=rgb[1];pixels[k++]=rgb[2];pixels[k++]=255;
  }
  const map=new T.DataTexture(pixels,W,W);
  map.colorSpace=T.SRGBColorSpace;map.generateMipmaps=true;
  map.minFilter=T.LinearMipmapLinearFilter;map.magFilter=T.LinearFilter;map.needsUpdate=true;
  return map;
}
const empty=()=>[0,0,0];

export async function makeEye(parent,s,{depth}) {
  const side=s<0?"R":"L",eye=group(parent,"Eye "+side);
  const make=(name,shade,cols=36,n=3,paint)=> {
    const mat=typeof shade==="string"?ink(shade):shade;
    const a=patch(eye,name+" "+side,mat,cols,n,empty,paint);
    a.frustumCulled=false;
    return (fn)=>a.reshape(fn,false);
  };
  const map=await iris(s<0?1:7,s>0);
  const marble=patch(eye,"Iris "+side,ink("#ffffff",{map}),48,19,empty);
  marble.frustumCulled=false;
  const uv=marble.geometry.attributes.uv;
  const lash=ink("#36182b"), taper=ink("#60283b");
  const liner=make("Lash","#ffffff",54,6,(u,v)=>color("#2c1426")
    .lerp(color("#843944"),.76*smooth(.36,.02,u)+.42*smooth(.63,1,u))
    .lerp(color("#bf505b"),.181*v*v));
  const lowerLash=make("Waterline","#fff",48,3,u=>color("#5a2137").lerp(color("#d88b84"),.92*bell((u-.38)/.29)));
  const shadow=make("Cast on sclera",ink("#725273",{opacity:.36,depthWrite:false,transparent:true}),45,3);
  const linerGlint=make("Eyeliner light","#c2736d",21,2);
  const edge=make("Lid edge","#fee7dc");
  const lid=make("Upper crease","#bc767a",44);
  const skinLight=make("Lid glint","#fff9ed");
  const lowerShine=make("Tear gloss","#fffafa",22);
  const brow=make("Eyebrow","#fff",36,5,u=>color("#4e415c").lerp(color("#928297"),.7*bell((u-.42)/.36)));
  const wings=[make("Wing",lash),make("Wing tip",lash),make("Wing under",taper)];
  const lashes=Array.from({length:6},(_,i)=>make("Flick "+i,i>2?lash:taper,9,3));
  const bottom=Array.from({length:4},(_,i)=>make("Lower lash "+i,taper,8,2));
  let old=[];
  return (look,blink,e)=>{
    const params=[look.x,look.y,blink,e.focus,e.wide,e.smile,e.raise,e.browTilt,e.happy];
    if(old.length&&old.every((a,i)=>Math.abs(a-params[i])<.001))return;
    old=params;
    const aimX=s*33.11+look.x*4.81,aimY=-7.58+look.y*3.91;
    const open=(1-blink)*clamp(1-.373*e.focus+.416*e.wide-.056*e.smile,.37,1.46);
    const span=38.84+1.35*e.wide;
    const X=u=>s*(15.14+span*u);
    const hump=u=>Math.max(0,4*u*(1-u));
    const low=u=>-11.64+3.87*u-8.39*hump(u)**.72+1.31*e.smile*hump(u)
      +blink*(3.71+6.54*e.happy)*hump(u);
    const upper=u=>low(u)+open*(17.73+1.87*u)*hump(u)**.736;
    const z=(x,y)=>depth(x,y)+.83+3.18*bell((Math.abs(x)-35.4)/15.46,(y+10.)/12.81);
    const V=(x,y,d=0)=>[x,y,z(x,y)+d];
    marble.reshape((u,v,i,j)=>{
      const x=X(u),y=mix(low(u),upper(u),v);
      uv.setXY(j*49+i,.5+(x-aimX)/62,.5+(y-aimY)/62);
      return V(x,y);
    },false);
    uv.needsUpdate=true;
    shadow((u,v)=>V(X(u),mix(upper(u),low(u),v*(.144+.029*u)),.21));
    const thick=u=>(.54+2.98*hump(u)**.69+1.96*u*u)*(1-.36*blink);
    liner((u,v)=>{
      const x=X(u)+s*1.8*u**3*v;
      const y=upper(u)+(v-.31)*thick(u);
      return V(x,y,.57+.44*Math.sin(pi*v));
    });
    linerGlint((u,v)=>{
      const t=.398+.392*u;
      return V(X(t),upper(t)+.41*thick(t)+v*.57*hump(u),1.09);
    });
    lowerLash((u,v)=>V(X(u),low(u)+(.29-v)*(.23+1.11*u**2+.25*bell((u-.15)/.16)),.36));
    edge((u,v)=>{
      const t=.173+.557*u;
      return V(X(t),low(t)-.5-v*.76*hump(u),.28);
    });
    const turn=(i,k,x0,y0,deltaX,deltaY,w,bow)=>{
      const a=X(x0),h=y0;
      k((u,v)=>{
        const x=a+s*deltaX*u;
        const y=h+deltaY*u-w*(1-u)**.82*(v-.53)+4*bow*u*(1-u);
        return V(x,y,1.19+i*.036);
      });
    };
    // Carry the contour through the outer canthus and taper the points
    // independently as they leave the lid. The lower spur folds on blink.
    wings[0]((u,v)=>{
      const root=.753+.246*v;
      const x=mix(X(root),X(1)+s*7.04,u);
      const y=mix(upper(root)+1.76-2.67*v,low(1)+5.83-5.01*blink,u)
        -u*(1-u)*(5.73-3.43*v);
      return V(x,y,1.23);
    });
    turn(2,wings[1],.878,upper(.878)+.66,7.57,5.26-6.9*blink,2.24*(1-.25*blink),-1.11);
    turn(3,wings[2],.918,low(.918)+.42,6.23,4.92-7.13*blink,1.81,-.84);
    lashes.forEach((fn,i)=>{
      const t=[.22,.42,.56,.72,.806,.879][i];
      turn(i,fn,t,upper(t)+.15*thick(t),1.+4.23*t,
        (2.79+3*t-(i%2)*.87)*(1-1.86*blink),.83+.64*t,-.68);
    });
    bottom.forEach((fn,i)=>{
      const t=.663+i*.071;
      turn(i,fn,t,low(t),.58+.49*i,-1.21-.62*(i%2)-.5*t,.54+.08*i,.14);
    });
    const crease=(u,v,extra)=>{
      const t=.058+.793*u,x=X(t),d=hump(u);
      const y=upper(t)+1.51+(4.05+1.57*blink-.63*e.wide)*d**.71+.27*e.raise+extra+v*.666*d;
      return [x,y,depth(x,y)+.57];
    };
    lid((u,v)=>crease(u,v*smooth(.81,.1,blink),0));
    skinLight((u,v)=>crease(u,v*.87*smooth(.81,.1,blink),1.04));
    lowerShine((u,v)=>{
      const t=.48+.25*u;
      return V(X(t),low(t)-1.48-v*.86*hump(u),.41);
    });
    brow((u,v)=>{
      const x=s*(15.56+39.14*u),dy=s<0?e.raise*.83:e.raise;
      const y=13.77+3.24*Math.sin(Math.PI*u)+.94*u+
        e.browTilt*(1.93*u-.91)*7.2+dy*7.2+(v-.5)*(.83+1.19*Math.sin(pi*(.12+u*.85)))*
        (1-u**3.2)*(.18+.82*smooth(-.04,.17,u));
      return [x,y,depth(x,y)+.49];
    });
  };
}
