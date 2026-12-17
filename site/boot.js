(function () {
  var D = 'https://anoma.ly/release/darkline/';
  var ua = navigator.userAgent;
  var p = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || '';
  var mobile = /Android|iPhone|iPad|iPod/i.test(ua) || (/Mac/.test(p) && navigator.maxTouchPoints > 1);
  var arm = /arm|aarch64/i.test(ua);
  var os = mobile ? 'web' : /Win/i.test(p) ? 'win' : /Mac/i.test(p) ? 'mac' : /Linux|X11|CrOS/i.test(p + ua) ? 'linux' : 'mac';
  var T = {
    mac: ['Download for macOS', D + 'desktop/dev/macos-arm64-dmg', 'Universal .dmg for Apple silicon and Intel.'],
    win: ['Download for Windows', D + 'desktop/dev/windows-' + (arm ? 'arm64' : 'x64') + '-setup', 'Installer for ' + (arm ? 'ARM64' : 'x64') + '.'],
    linux: ['Download for Linux', D + 'desktop/dev/linux-' + (arm ? 'arm64' : 'x64') + '-appimage', 'AppImage for ' + (arm ? 'ARM64' : 'x64') + '. Also .deb, .rpm and .tar.gz.'],
    cli: ['Copy install command', '#', /Win/i.test(p) ? 'irm ' + D + 'cli/dev/install-ps1 | iex' : 'curl -fsSL ' + D + 'cli/dev/install-sh | sh'],
    web: ['Desktop downloads', '#mac', 'Available for macOS, Windows and Linux.']
  };
  var get = document.getElementById('get');
  var label = document.getElementById('get-label');
  var detail = document.getElementById('get-detail');
  var cur;
  function pick(k) {
    cur = k;
    label.textContent = T[k][0];
    get.href = T[k][1];
    detail.textContent = T[k][2];
    detail.classList.toggle('mono', k === 'cli');
    [].forEach.call(document.querySelectorAll('.os button'), function (b) {
      b.setAttribute('aria-pressed', String(b.dataset.os === k));
    });
  }
  pick(os);
  document.querySelector('.os').addEventListener('click', function (e) {
    if (e.target.dataset.os) pick(e.target.dataset.os);
  });
  get.addEventListener('click', function (e) {
    if (cur === 'web') {
      e.preventDefault();
      pick('mac');
      return;
    }
    if (cur !== 'cli') return;
    e.preventDefault();
    var text = T.cli[2];
    if (navigator.clipboard) {
      navigator.clipboard.writeText(text).then(function () {
        label.textContent = 'Copied';
        setTimeout(function () {
          if (cur === 'cli') label.textContent = T.cli[0];
        }, 1400);
      }, function () {});
    }
  });
  try {
    if (localStorage.getItem('darkline.trace')) {
      document.body.classList.add('traced');
      document.getElementById('trace').hidden = false;
    }
  } catch (e) {}
})();

if (!globalThis.GPUShaderStage) globalThis.GPUShaderStage = { VERTEX: 1, FRAGMENT: 2, COMPUTE: 4 };

// Start the 3D office only after the controls have painted.
const office = () => import('./js/main.js');
if (window.PerformanceObserver?.supportedEntryTypes?.includes('paint')) {
  const afterPaint = new PerformanceObserver((list) => {
    if (list.getEntriesByName('first-contentful-paint').length) {
      afterPaint.disconnect();
      clearTimeout(deadline);
      office();
    }
  });
  const deadline = setTimeout(() => { afterPaint.disconnect(); office(); }, 1500);
  afterPaint.observe({ type: 'paint', buffered: true });
} else {
  requestAnimationFrame(() => requestAnimationFrame(office));
}