(function(){
var mg=document.getElementById('mg'),id=mg.dataset.id,dir=mg.dataset.dir;
var msg=document.getElementById('mg-msg'),bar=document.getElementById('mg-bar'),fi=document.getElementById('mg-file');
function say(t,bad){msg.hidden=!t;msg.textContent=t||'';msg.className='mgmsg'+(bad?' bad':'')}
function q(o){var a=[];for(var k in o){a.push(k+'='+encodeURIComponent(o[k]))}return a.join('&')}
function call(op,o,done){
 var x=new XMLHttpRequest();x.open('POST','/w/'+id+'/'+op+'?'+q(o));x.setRequestHeader('X-Requested-With','slnas');
 x.onload=function(){done(x.status===200,x.responseText)};x.onerror=function(){done(false,'Could not reach the server.')};x.send();
}
function after(ok,t){if(ok){location.reload()}else{say(t,true)}}
document.getElementById('mg-new').onclick=function(){
 var n=prompt('Name of the new folder');if(!n)return;
 call('mkdir',{dir:dir,name:n},after);
};
document.addEventListener('click',function(ev){
 var b=ev.target.closest&&ev.target.closest('button[data-act]');if(!b)return;
 var n=b.dataset.n;
 if(b.dataset.act==='rename'){
  var t=prompt('New name for "'+n+'"',n);if(!t||t===n)return;
  call('rename',{dir:dir,name:n,to:t},after);
 }else if(confirm('Move "'+n+'" to the trash? The server owner can still recover it until the trash is emptied.')){
  call('delete',{dir:dir,name:n},after);
 }
});
document.getElementById('mg-up').onclick=function(){fi.click()};
fi.onchange=function(){
 var files=Array.prototype.slice.call(fi.files),i=0,bad=0;
 if(!files.length)return;
 function next(){
  if(i>=files.length){bar.hidden=true;if(bad){say(bad+' of '+files.length+' files failed. The others were uploaded.',true);setTimeout(function(){location.reload()},3000)}else{location.reload()}return}
  var f=files[i];say('Uploading '+f.name+' ('+(i+1)+' of '+files.length+')');
  bar.hidden=false;bar.firstChild.style.width='0%';
  var x=new XMLHttpRequest();x.open('PUT','/w/'+id+'/upload?'+q({dir:dir,name:f.name}));
  x.setRequestHeader('X-Requested-With','slnas');
  x.upload.onprogress=function(e){if(e.lengthComputable)bar.firstChild.style.width=(100*e.loaded/e.total)+'%'};
  x.onload=function(){if(x.status!==200){bad++;say(f.name+': '+x.responseText,true)}i++;next()};
  x.onerror=function(){bad++;say(f.name+': could not reach the server.',true);i++;next()};
  x.send(f);
 }
 next();
};
})();
