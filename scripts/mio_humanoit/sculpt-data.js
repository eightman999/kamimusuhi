// Only the portable file embeds bytes. The resident requests its one same-origin
// asset when the portrait is opened, never an arbitrary URL from the mesh.
export async function statueBytes() {
  const packed=document.getElementById("mioMesh");
  let body;
  if(packed){
    const bytes=Uint8Array.fromBase64?Uint8Array.fromBase64(packed.textContent):
      Uint8Array.from(atob(packed.textContent),c=>c.charCodeAt(0));
    body=new Blob([bytes]).stream();
  }else{
    const res=await fetch("/assets/mio/sculpt.gz",{mode:"same-origin",redirect:"error"});
    if([401,403,404].includes(res.status))return null;
    if(!res.ok)throw Error("Missing sculpture");
    body=res.body;
  }
  const binary=await new Response(body.pipeThrough(new DecompressionStream("gzip"))).arrayBuffer();
  const view=new DataView(binary);
  if(binary.byteLength>38e6||view.getUint32(0,true)!==0x46546c67||view.getUint32(8,true)!==binary.byteLength)
    throw Error("Invalid sculpture");
  const header=new TextDecoder().decode(new Uint8Array(binary,20,view.getUint32(12,true)));
  const doc=JSON.parse(header);
  if(doc.buffers.length!==1||doc.buffers[0].uri!==undefined||doc.images?.length)
    throw Error("Non-embedded sculpture");
  return binary;
}
