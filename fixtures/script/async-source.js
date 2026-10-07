(() => {
  const node=document.currentScript;
  const id=node ? node.id : 'shadow';
  if(id==='ordered-one') {asyncAssert(asyncOrderStage===0,'ordered first');asyncOrderStage=1;}
  if(id==='ordered-two') {asyncAssert(asyncOrderStage===1,'ordered second');asyncOrderStage=2;}
  asyncTrace.push(id);
  Promise.resolve().then(()=>{
    asyncAssert(document.currentScript===node,'cleanup currentScript '+id);
    asyncTrace.push('micro-'+id);
  });
})();
