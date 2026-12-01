try{
  var d=document.documentElement,t=localStorage.getItem('theme');if(t==='dark'||t==='light')d.dataset.theme=t;
  // language: ?lang=it|en is an explicit choice and is remembered; otherwise follow the saved choice, then the browser
  var q=new URLSearchParams(location.search).get('lang');
  if(q==='it'||q==='en')localStorage.setItem('lang',q);
  else if(location.pathname==='/'&&!location.search){var w=localStorage.getItem('lang')||((navigator.language||'it').toLowerCase().indexOf('it')===0?'it':'en');if(w!==d.lang&&w==='en')location.replace('/?lang=en')}
}catch(e){}
