// Puts the visitor's own system first. Without this script the page still works:
// both buttons show, Mac first.
(function () {
  var box = document.getElementById('downloads');
  if (!box) return;
  var ua = navigator.userAgent || '';
  var platform = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || '';
  var os = /Win/i.test(platform) || /Windows/i.test(ua) ? 'windows' : /Mac/i.test(platform) || /Mac OS X/i.test(ua) ? 'mac' : '';
  if (!os) return;
  var mine = box.querySelector('[data-os="' + os + '"]');
  if (!mine) return;
  box.querySelectorAll('.dl').forEach(function (a) { a.classList.remove('dl-primary'); });
  mine.classList.add('dl-primary');
  box.insertBefore(mine, box.firstChild);
})();
