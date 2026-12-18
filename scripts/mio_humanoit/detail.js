// Software WebGL can take several seconds to rasterize two million
// triangles. Keep the sculpt and articulation, reducing only regular
// parametric grids. Endpoints at the cuffs, collar and lashes stay fixed.
export function softwareGL(gl) {
  const info=gl.getExtension("WEBGL_debug_renderer_info");
  return !!info && /swiftshader|llvmpipe|software rasterizer|softpipe|lavapipe/i.test(
    gl.getParameter(info.UNMASKED_RENDERER_WEBGL));
}

export function simpleGrids(root) {
  const rows=(n,min,density)=>{
    const count=Math.min(n,Math.max(min,Math.ceil(n/density)));
    return Array.from({length:count+1},(_,i)=>Math.round(i*n/count));
  };
  const used=new Set();
  root.traverse(obj=>{
    if(!obj.isMesh)return;
    if(["Ear fluff","Loose silver fibres"].includes(obj.name)){
      obj.visible=false;
      return;
    }
    const geo=obj.geometry;
    if(!obj.userData.grid||used.has(geo)||["Mio · face","Wrapped silk","Folded lapel"].includes(obj.name)||
        obj.parent.name.startsWith("Eye ")||obj.parent.name==="Lips")return;
    used.add(geo);
    const [nx,ny]=obj.userData.grid;
    const hair=!!geo.attributes.hairAxis;
    const round=geo.type==="TubeGeometry";
    const ix=rows(nx,hair?9:round?4:nx>=30?18:6,hair?2:3);
    const iy=rows(ny,hair?21:round?6:ny>=30?13:3,hair?4:3);
    const indices=[];
    for(let j=1;j<iy.length;j++)for(let i=1;i<ix.length;i++){
      const a=(nx+1)*iy[j-1]+ix[i-1],b=(nx+1)*iy[j-1]+ix[i];
      const c=(nx+1)*iy[j]+ix[i-1],d=(nx+1)*iy[j]+ix[i];
      indices.push(a,b,c,c,b,d);
    }
    if(indices.length<geo.index.count)geo.setIndex(indices);
  });
}
