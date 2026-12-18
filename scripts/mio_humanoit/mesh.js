// Character coordinates are millimetres, +y up, +z towards the viewer.
import * as T from "three";
export {T};
export const V = (x,y,z) => new T.Vector3(x,y,z);
export const color = hex => new T.Color(hex);
export const clamp = (v,a=0,b=1) => Math.min(Math.max(v,a),b);
export const mix = (a,b,t) => a+(b-a)*t;
export const smooth = (a,b,x) => { const t=clamp((x-a)/(b-a)); return t*t*(3-2*t); };
export const TAU = Math.PI*2;
export const bell = (x,y=0) => Math.exp(-x*x-y*y);
export const xyz = ([x,y,z]) => V(x,y,z);
export const curve = pts => new T.CatmullRomCurve3(pts.map(xyz),false,"centripetal");

export function group(parent,name,x=0,y=0,z=0) {
  const out = new T.Group();
  out.name = name;
  out.position.set(x,y,z);
  if (parent) parent.add(out);
  return out;
}
export function satin(base,opts={}) {
  return new T.MeshStandardMaterial({
    name:typeof base==="string"?base:"paint",color:base,side:T.DoubleSide,
    metalness:.035,roughness:.69,...opts
  });
}
export function ink(base,opts={}) {
  return new T.MeshBasicMaterial({color:base,side:T.DoubleSide,...opts});
}
export function metal(base) {
  const mat=satin(base,{metalness:.65,roughness:.26});
  mat.customProgramCacheKey=()=>"mio-studio-polish";
  mat.onBeforeCompile=shader=>{
    shader.fragmentShader=shader.fragmentShader.replace("#include <opaque_fragment>",`
      vec3 pane=reflect(-normalize(vViewPosition),normal);
      float boxLight=pow(max(0.,dot(pane,normalize(vec3(-.5,.72,.3)))),9.);
      float strip=exp(-pow(abs(pane.y+.27*pane.x-.45)*11.,2.));
      float floorStrip=exp(-pow(abs(pane.y+.4)*9.,2.));
      float streak=exp(-pow(abs(pane.x-.84)*18.,2.));
      outgoingLight+=mix(diffuseColor.rgb,vec3(.9,.95,1.),.4)*
        (.64*boxLight+.46*strip+.32*floorStrip+.56*streak);
      #include <opaque_fragment>
    `);
  };
  return mat;
}

export function mesh(parent,name,geo,mat) {
  const m = new T.Mesh(geo,mat);
  m.name = name;
  parent.add(m);
  return m;
}
const sphere = new T.SphereGeometry(1,24,16);
export function oval(parent,name,mat,pos,scale) {
  const m=mesh(parent,name,sphere,mat);
  m.position.set(...pos);m.scale.set(...scale);
  return m;
}
export function jewel(parent,name,mat,pos,scale) {
  const m=mesh(parent,name,new T.OctahedronGeometry(1),mat);
  m.position.set(...pos);m.scale.set(...scale);
  return m;
}

// The parametric patches preserve per-vertex color and can be driven in place.
export function patch(parent,name,mat,nx,ny,pos,paint) {
  const geo = new T.BufferGeometry(), count=(nx+1)*(ny+1);
  const uv=[],indices=[],colors=[];
  for (let j=0;j<=ny;j++) for(let i=0;i<=nx;i++) {
    const k=j*(nx+1)+i, u=i/nx,v=j/ny;
    uv.push(u,v);
    if(paint) colors.push(...paint(u,v).toArray());
    if(i<nx&&j<ny) indices.push(k,k+1,k+nx+1,k+nx+1,k+1,k+nx+2);
  }
  geo.setIndex(indices);
  geo.setAttribute("position",new T.BufferAttribute(new Float32Array(count*3),3));
  geo.setAttribute("uv",new T.Float32BufferAttribute(uv,2));
  if(paint) {
    geo.setAttribute("color",new T.Float32BufferAttribute(colors,3));
    mat.vertexColors=true;
  }
  const result=mesh(parent,name,geo,mat);
  result.userData.grid=[nx,ny];
  result.reshape = (f=pos, normals=true) => {
    const a=geo.attributes.position;
    for (let j=0,k=0;j<=ny;j++) for (let i=0;i<=nx;i++,k++) {
      const p=f(i/nx,j/ny,i,j);
      a.setXYZ(k,p[0],p[1],p[2]);
    }
    a.needsUpdate=true;
    if(normals) geo.computeVertexNormals();
  };
  result.reshape();
  return result;
}

// Monotone interpolation at the row boundaries avoids overshoot at the chin.
export function profile(rows,y,k) {
  let i=0;
  while (i<rows.length-2 && y>rows[i+1][0]) i++;
  const p=rows[i],q=rows[i+1],a=rows[i-1]||p,b=rows[i+2]||q;
  const len=q[0]-p[0], t=clamp((y-p[0])/len),s=t*t;
  const slope=(l,m,r) => {
    const d=(m[k]-l[k])/(m[0]-l[0]||1), e=(r[k]-m[k])/(r[0]-m[0]||1);
    return d*e>0?len*2*d*e/(d+e):0;
  };
  return mix(p[k],q[k],s*(3-2*t))+t*(1-t)*((1-t)*slope(a,p,q)-t*slope(p,q,b));
}

export function ring(rows,u,y) {
  const a=(u-.5)*TAU;
  return [profile(rows,y,1)*Math.sin(a),y,profile(rows,y,3)+profile(rows,y,2)*Math.cos(a)];
}
export function shell(parent,name,mat,rows,options={}) {
  const {nx=48,ny=32,edit,paint}=options;
  return patch(parent,name,mat,nx,ny,(u,v)=>{
    const p=ring(rows,u,mix(rows[0][0],rows.at(-1)[0],v));
    return edit?edit(p,u,v):p;
  },paint);
}
export function thread(parent,name,mat,points,r=1,steps=20,sides=7) {
  const path=curve(points);
  const geo=new T.TubeGeometry(path,steps,typeof r==="function"?1:r,sides,false);
  if(typeof r==="function") {
    const a=geo.attributes.position;
    for(let i=0;i<=steps;i++) {
      const p=path.getPointAt(i/steps), radius=r(i/steps);
      for(let j=0;j<=sides;j++) {
        const k=i*(sides+1)+j;
        a.setXYZ(k,mix(p.x,a.getX(k),radius),mix(p.y,a.getY(k),radius),mix(p.z,a.getZ(k),radius));
      }
    }
  }
  const obj=mesh(parent,name,geo,mat);
  obj.userData.grid=[sides,steps];
  return obj;
}

export function disposeTree(root) {
  const resources=new Set();
  root.traverse(o=>{
    if (o.geometry) resources.add(o.geometry);
    if(o.material) for(const mat of [o.material].flat()) {
      resources.add(mat);
      for(const v of Object.values(mat)) if(v?.isTexture) resources.add(v);
      for(const v of Object.values(mat.uniforms||{})) if(v.value?.isTexture) resources.add(v.value);
    }
  });
  for (const r of resources) r.dispose();
}
