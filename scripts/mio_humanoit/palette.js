// Keep the glTF face and hair in the same palette when viewed outside
// the studio. KHR_materials_unlit carries the cel colours per vertex.
// Bake the reference lighting once, without screen-space outlines or AO.
import {T,V,ink,color,smooth,bell,clamp,mix} from "./mesh.js";

export function palettesForGlb(){
  const mats=new Map();
  const paper=color("#ffe5d7"),sky=color("#deeaff"),blush=color("#ff9387"),warm=color("#e8a19b"),shadow=color("#7b7ca9");
  const key=V(-.52,.81,1.1).normalize(), local=V(), n=V();
  const c=color("#fff"),m=new T.Matrix3();
  return (node,geo)=>{
    const mat=node.material;
    const hair=!!node.geometry.attributes.hairAxis;
    const face=mat.name==="Mio cel face",skin=mat.name==="Mio cel skin";
    const cloth=mat.name.startsWith("Mio · ");
    if(!hair&&!face&&!skin&&!cloth)return mat;
    if(!mats.has(mat)){
      const flat=ink("#ffffff",{vertexColors:true});
      flat.name=mat.name;
      mats.set(mat,flat);
    }
    const src=node.geometry.attributes;
    const p=src.position,normal=src.normal,pigment=src.color;
    const rgb=new Uint8Array(p.count*3);
    m.getNormalMatrix(node.matrixWorld);
    for(let i=0;i<p.count;i++){
      local.fromBufferAttribute(p,i);
      n.fromBufferAttribute(normal,i).applyNormalMatrix(m);
      if(n.z<0)n.negate();
      const d=n.dot(key),a=Math.abs(local.x),y=local.y;
      c.copy(mat.color);
      if(pigment&&mat.vertexColors){
        c.r*=pigment.getX(i);c.g*=pigment.getY(i);c.b*=pigment.getZ(i);
      }
      if(face){
        const front=smooth(13,59,local.z);
        c.lerp(blush,.22*front*bell((a-41)/18,(y+25)/9));
        c.lerp(warm,.26*smooth(17,39,y)+.27*(1-smooth(-.11,.3,d))*smooth(30,61,a));
        c.lerp(warm,.21*front*bell(a/3.3,(y+36.6)/3.9));
      }
      if(skin){
        c.lerp(paper,.67);
        c.lerp(warm,.53*(1-smooth(-.07,.27,d)));
      }
      if(hair){
        const g=src.uv.getX(i);
        const tress=.5+.5*Math.cos(41*g);
        const level=d+.17*(tress-.5);
        const line=y+.00471*local.x**2-67+5.81*tress+3.9*Math.sin(94*g);
        const shine=smooth(5,-3,line)*smooth(-17,-8,line)*smooth(15,60,local.z)*smooth(.13,.86,level);
        const pale=smooth(.15,.68,c.r);
        c.multiplyScalar(.808+.108*level);
        c.lerp(shadow,pale*(1-smooth(.05,.33,level))*.38);
        c.lerp(sky,.16*bell((level-.926)/.059)+.63*shine);
        c.addScalar(.32*shine);
        c.multiplyScalar(.71+.29*smooth(.052,.33,n.z));
      }
      if(cloth){
        const velvet=mat.name.includes("velvet");
        const lit=.41*(.54+.46*d)+.59*smooth(.16,.33,d);
        const value=mix(.52,1.,lit);
        c.r*=value;c.g*=value*.978;c.b*=value+.061*(1.-lit);
        if(velvet)c.addScalar(.018*lit+.023*smooth(.87,.956,d));
        else if(!mat.name.includes("braid"))c.addScalar(.033*lit);
      }
      rgb[3*i]=Math.round(clamp(c.r)*255);
      rgb[3*i+1]=Math.round(clamp(c.g)*255);
      rgb[3*i+2]=Math.round(clamp(c.b)*255);
    }
    geo.setAttribute("color",new T.Uint8BufferAttribute(rgb,3,true));
    return mats.get(mat);
  };
}
