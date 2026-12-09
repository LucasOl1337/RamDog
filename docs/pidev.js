/* pidev kit: nav móvel, intro em estágios, scroll-sync, abas com indicador, copiar. Sem dependências. */
(function(){
  var d=document,root=d.documentElement;root.classList.add('js');
  var reduce=matchMedia('(prefers-reduced-motion: reduce)').matches;
  /* nav móvel */
  var nav=d.querySelector('.nav'),tg=d.querySelector('.nav-toggle');
  if(nav&&tg){tg.addEventListener('click',function(){var o=nav.hasAttribute('data-open');o?nav.removeAttribute('data-open'):nav.setAttribute('data-open','');tg.setAttribute('aria-expanded',String(!o))});
    nav.querySelectorAll('.nav-links a').forEach(function(a){a.addEventListener('click',function(){nav.removeAttribute('data-open');tg.setAttribute('aria-expanded','false')})})}
  /* intro em estágios */
  d.querySelectorAll('[data-intro]').forEach(function(el,i){el.style.setProperty('--i',el.getAttribute('data-intro')||i)});
  d.querySelectorAll('.hero h1 .ln').forEach(function(el,i){el.style.setProperty('--i',i)});
  /* revelar ao entrar */
  var fades=d.querySelectorAll('.fade');
  if('IntersectionObserver' in window&&!reduce){var fo=new IntersectionObserver(function(es){es.forEach(function(e){if(e.isIntersecting){e.target.classList.add('in');fo.unobserve(e.target)}})},{threshold:.12});fades.forEach(function(el){fo.observe(el)})}
  else fades.forEach(function(el){el.classList.add('in')});
  /* scroll-sync: capítulo ativo acende, palco troca a figura */
  var chapters=[].slice.call(d.querySelectorAll('.story .chapter')),shots=[].slice.call(d.querySelectorAll('.stage .shot'));
  function activate(i){chapters.forEach(function(c,k){c.classList.toggle('is-active',k===i)});shots.forEach(function(s){s.classList.toggle('is-on',s.getAttribute('data-for').split(',').indexOf(String(i))>-1)})}
  if(chapters.length&&'IntersectionObserver' in window){
    activate(0);
    var so=new IntersectionObserver(function(es){es.forEach(function(e){if(e.isIntersecting)activate(chapters.indexOf(e.target))})},{rootMargin:'-42% 0px -48% 0px'});
    chapters.forEach(function(c){so.observe(c)});
  }else if(chapters.length)activate(0);
  /* abas deslizantes */
  d.querySelectorAll('.dock').forEach(function(dock){
    var tabs=[].slice.call(dock.querySelectorAll('.dock-tab')),ind=dock.querySelector('.dock-ind');
    function place(t){if(!ind||!t)return;ind.style.width=t.offsetWidth+'px';ind.style.transform='translateX('+t.offsetLeft+'px)'}
    function sel(t){tabs.forEach(function(x){x.setAttribute('aria-selected',String(x===t))});place(t);var k=t.getAttribute('data-tab');dock.querySelectorAll('[data-pane]').forEach(function(p){p.hidden=p.getAttribute('data-pane')!==k});dock.dispatchEvent(new CustomEvent('dock-select',{detail:k}))}
    tabs.forEach(function(t){t.addEventListener('click',function(){sel(t)})});
    var cur=tabs.filter(function(t){return t.getAttribute('aria-selected')==='true'})[0]||tabs[0];
    if(cur){place(cur);addEventListener('resize',function(){place(dock.querySelector('.dock-tab[aria-selected=true]'))});if(d.fonts&&d.fonts.ready)d.fonts.ready.then(function(){place(dock.querySelector('.dock-tab[aria-selected=true]'))})}
  });
  /* copiar */
  d.querySelectorAll('[data-copy]').forEach(function(b){
    b.addEventListener('click',function(){
      var id=b.getAttribute('data-copy'),src=id==='pane'?b.closest('.dock').querySelector('[data-pane]:not([hidden])'):d.getElementById(id);if(!src)return;
      var txt=src.innerText.replace(/^\$ /gm,'').trim(),old=b.getAttribute('data-label')||b.textContent;b.setAttribute('data-label',old);
      var done=function(ok){b.textContent=ok?(b.getAttribute('data-done')||'Copied'):(b.getAttribute('data-fail')||'Select to copy');setTimeout(function(){b.textContent=old},1800)};
      if(navigator.clipboard&&navigator.clipboard.writeText)navigator.clipboard.writeText(txt).then(function(){done(true)},function(){done(false)});else done(false);
    });
  });
})();
