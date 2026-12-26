// Tequila's website: the menu on narrow screens, the download that fits the
// visitor's computer, the newest release from GitHub, the Discord counts, the
// picture viewer and the release notes, with pictures. Every page works
// without it; it fills in the details.

(function () {
  'use strict';

  var REPO = 'ifpintac/tequila';
  var RELEASES = 'https://github.com/' + REPO + '/releases';
  var API = 'https://api.github.com/repos/' + REPO + '/releases';

  // ---------- Menu ----------

  var menu = document.querySelector('.menu-button');
  var nav = document.querySelector('.nav');
  if (menu && nav) {
    menu.addEventListener('click', function () {
      var open = nav.classList.toggle('open');
      menu.setAttribute('aria-expanded', open ? 'true' : 'false');
      menu.querySelector('.icon').textContent = open ? '' : '';
    });
  }

  // ---------- Reveal on scroll ----------

  var reveals = document.querySelectorAll('.reveal');
  if ('IntersectionObserver' in window) {
    var seen = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          entry.target.classList.add('seen');
          seen.unobserve(entry.target);
        }
      });
    }, { rootMargin: '0px 0px -8% 0px' });
    reveals.forEach(function (el) { seen.observe(el); });
  } else {
    reveals.forEach(function (el) { el.classList.add('seen'); });
  }

  // ---------- How close to Stable ----------

  // The roadmap's loading bar counts its own checklist: a step done counts
  // in full, one under way counts half, so ticking a step moves the bar.
  document.querySelectorAll('[data-progress]').forEach(function (box) {
    var steps = box.querySelectorAll('.milestones li');
    if (!steps.length) return;
    var score = 0;
    steps.forEach(function (li) { score += li.classList.contains('done') ? 1 : li.classList.contains('doing') ? 0.5 : 0; });
    var percent = Math.round(score / steps.length * 100);
    box.querySelectorAll('[data-progress-value]').forEach(function (el) { el.textContent = percent; });
    var track = box.querySelector('.progress-track');
    if (track) track.setAttribute('aria-valuenow', percent);
    var fill = box.querySelector('.progress-fill');
    if (fill) fill.style.setProperty('--p', percent + '%');
  });

  // ---------- Which computer is this? ----------

  // A best guess from what the browser says: an Intel Mac can't be told
  // from an Apple silicon one by the user agent alone, so a Mac is offered
  // Apple silicon, with the Intel build beside it.
  function platform() {
    var ua = navigator.userAgent || '';
    var hint = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || '';
    if (/Android|iPhone|iPad|iPod/i.test(ua)) return 'mobile';
    if (/Win/i.test(hint) || /Windows/i.test(ua)) return 'windows';
    if (/Mac/i.test(hint) || /Macintosh/i.test(ua)) return 'mac';
    if (/Linux/i.test(hint) || /Linux|X11/i.test(ua)) return 'linux';
    return 'other';
  }

  var NAMES = { windows: 'Windows', mac: 'Mac', intel: 'Intel Mac', linux: 'Linux' };

  // Each platform's file in a release, by the names the release workflows
  // give them.
  function assetFor(assets, which) {
    return assets.find(function (a) {
      var n = a.name;
      if (which === 'windows') return /^Tequila-Setup-.*\.exe$/.test(n);
      if (which === 'portable') return /^Tequila-Portable-.*-windows\.zip$/.test(n);
      if (which === 'mac') return /^Tequila-[\d.]+\.dmg$/.test(n);
      if (which === 'intel') return /-intel\.dmg$/.test(n);
      if (which === 'linux') return /linux-x86_64\.tar\.gz$/.test(n);
      return false;
    });
  }

  function megabytes(bytes) {
    return Math.round(bytes / 1048576) + ' MB';
  }

  function versionOf(release) {
    return (release.tag_name || '').replace(/^v/, '');
  }

  function niceDate(iso) {
    try {
      return new Date(iso).toLocaleDateString(undefined, { year: 'numeric', month: 'long', day: 'numeric' });
    } catch (e) {
      return iso.slice(0, 10);
    }
  }

  var mine = platform();

  // Download buttons say which computer they are for before GitHub answers.
  document.querySelectorAll('[data-download]').forEach(function (button) {
    var label = button.querySelector('[data-label]');
    if (label && NAMES[mine]) label.textContent = 'Download for ' + NAMES[mine];
  });

  document.querySelectorAll('.platform[data-platform]').forEach(function (card) {
    if (card.getAttribute('data-platform') === mine) {
      card.classList.add('mine');
      var title = card.querySelector('h3');
      if (title) title.insertAdjacentHTML('beforeend', '<span class="badge">This computer</span>');
    }
  });

  var latest = null;
  function withLatest(then) {
    if (latest) return then(latest);
    fetch(API + '/latest', { headers: { Accept: 'application/vnd.github+json' } })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.json(); })
      .then(function (release) { latest = release; then(release); })
      .catch(function () { /* the links already go to the Releases page */ });
  }

  if (document.querySelector('[data-download], [data-version], .platform[data-platform]')) {
    withLatest(function (release) {
      var assets = release.assets || [];
      document.querySelectorAll('[data-version]').forEach(function (el) {
        el.textContent = versionOf(release);
      });
      document.querySelectorAll('[data-released]').forEach(function (el) {
        el.textContent = niceDate(release.published_at);
      });
      document.querySelectorAll('[data-download]').forEach(function (button) {
        var asset = NAMES[mine] && assetFor(assets, mine);
        if (asset) button.href = asset.browser_download_url;
      });
      document.querySelectorAll('.platform[data-platform]').forEach(function (card) {
        var asset = assetFor(assets, card.getAttribute('data-platform'));
        if (!asset) return;
        var link = card.querySelector('a.button');
        if (link) {
          link.href = asset.browser_download_url;
          var size = link.querySelector('[data-size]');
          if (size) size.textContent = megabytes(asset.size);
        }
        var file = card.querySelector('.file');
        if (file) file.textContent = asset.name;
      });
      // The Windows portable zip, and what is said about it: hidden until the
      // latest release has one, which releases before it don't.
      var portable = assetFor(assets, 'portable');
      if (portable) {
        document.querySelectorAll('[data-portable]').forEach(function (el) {
          if (el.tagName === 'A') {
            el.href = portable.browser_download_url;
            el.title = portable.name;
            var size = el.querySelector('[data-size]');
            if (size) size.textContent = megabytes(portable.size);
          }
          el.hidden = false;
        });
      }
    });
  }

  // ---------- Discord ----------

  // How many people are on the server, and how many are there now, from
  // Discord's public invite lookup. The links work without it.
  var INVITE = 'Na5T2qgQBX';
  if (document.querySelector('[data-discord-members], [data-discord-online]')) {
    fetch('https://discord.com/api/v10/invites/' + INVITE + '?with_counts=true')
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.json(); })
      .then(function (invite) {
        var members = invite.approximate_member_count, online = invite.approximate_presence_count;
        document.querySelectorAll('[data-discord-members]').forEach(function (el) {
          if (members) { el.textContent = members + ' members'; el.hidden = false; }
        });
        document.querySelectorAll('[data-discord-online]').forEach(function (el) {
          if (online) { el.textContent = online + ' online now'; el.hidden = false; }
        });
      })
      .catch(function () { /* the counts stay hidden */ });
  }

  // ---------- Picture viewer ----------

  // Any picture marked data-zoom opens full size, the release notes' too,
  // which arrive after the page has loaded.
  var box = null, big = null;
  function closeViewer() {
    if (!box) return;
    box.classList.remove('open');
    big.removeAttribute('src');
  }
  document.addEventListener('click', function (e) {
    var img = e.target.closest && e.target.closest('img[data-zoom]');
    if (!img) return;
    if (!box) {
      box = document.createElement('div');
      box.className = 'lightbox';
      box.setAttribute('role', 'dialog');
      box.setAttribute('aria-modal', 'true');
      box.setAttribute('aria-label', 'Picture');
      box.innerHTML = '<img alt=""><button type="button" aria-label="Close"><i class="icon" aria-hidden="true"></i></button>';
      document.body.appendChild(box);
      big = box.querySelector('img');
      box.addEventListener('click', closeViewer);
      document.addEventListener('keydown', function (k) { if (k.key === 'Escape') closeViewer(); });
    }
    big.src = img.getAttribute('data-zoom') || img.currentSrc || img.src;
    big.alt = img.alt;
    box.classList.add('open');
  });

  // ---------- Taken apart ----------

  // An exploded view's frames under a slider. The still in the page is the
  // last frame; the others are fetched when the picture comes near, and it
  // plays through once, unless the visitor prefers less motion.
  document.querySelectorAll('[data-apart]').forEach(function (view) {
    var img = view.querySelector('img');
    var bar = view.querySelector('.apart-bar');
    var slider = view.querySelector('input[type="range"]');
    var folder = view.getAttribute('data-apart');
    var last = parseInt(view.getAttribute('data-frames'), 10) - 1;
    if (!img || !bar || !slider || !(last > 0)) return;
    var frames = [], loading = null, playing = 0, touched = false;
    bar.hidden = false;

    function load() {
      if (loading) return loading;
      var waits = [];
      for (var i = 0; i <= last; i++) {
        var frame = new Image();
        frame.src = folder + (i < 10 ? '0' : '') + i + '.jpg';
        frames.push(frame);
        waits.push(frame.decode ? frame.decode().catch(function () {}) : Promise.resolve());
      }
      loading = Promise.all(waits);
      return loading;
    }
    function show(i) {
      load();
      if (frames[i]) img.src = frames[i].src;
    }
    slider.addEventListener('input', function () {
      touched = true;
      cancelAnimationFrame(playing);
      show(parseInt(slider.value, 10));
    });
    slider.addEventListener('focus', load);
    slider.addEventListener('pointerenter', load);

    var still = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
    var saving = navigator.connection && navigator.connection.saveData;
    if (still || saving || !('IntersectionObserver' in window)) return;
    function play() {
      if (touched) return;
      var start = null, seconds = 1.8;
      playing = requestAnimationFrame(function step(now) {
        if (touched) return;
        if (start === null) start = now;
        var t = Math.min((now - start) / 1000 / seconds, 1);
        var i = Math.round(t * last);
        slider.value = i;
        show(i);
        if (t < 1) playing = requestAnimationFrame(step);
      });
    }
    var near = new IntersectionObserver(function (entries) {
      if (!entries[0].isIntersecting) return;
      near.disconnect();
      load();
    }, { rootMargin: '600px 0px' });
    near.observe(view);
    var inView = new IntersectionObserver(function (entries) {
      if (!entries[0].isIntersecting) return;
      inView.disconnect();
      load().then(play);
    }, { threshold: 0.6 });
    inView.observe(view);
  });

  // ---------- Feature finder ----------

  // The Learn page's table of every feature: narrowed as you type, and by
  // level. Without the script the whole table shows.
  var finder = document.querySelector('[data-finder]');
  if (finder) {
    var field = finder.querySelector('input[type="search"]');
    var chips = finder.querySelectorAll('.chip[data-level]');
    var rows = finder.querySelectorAll('tbody tr');
    var groups = finder.querySelectorAll('.finder-group');
    var count = finder.querySelector('.finder-count');
    var empty = finder.querySelector('.finder-empty');
    var level = 'all';
    rows.forEach(function (row) { row.setAttribute('data-text', row.textContent.toLowerCase()); });

    var apply = function () {
      var words = (field.value || '').toLowerCase().split(/\s+/).filter(Boolean);
      var shown = 0;
      rows.forEach(function (row) {
        var text = row.getAttribute('data-text');
        var ok = (level === 'all' || row.getAttribute('data-level') === level) &&
          words.every(function (w) { return text.indexOf(w) !== -1; });
        row.hidden = !ok;
        if (ok) shown++;
      });
      groups.forEach(function (group) {
        group.hidden = !group.querySelector('tbody tr:not([hidden])');
      });
      if (count) count.textContent = shown + ' of ' + rows.length + ' features';
      if (empty) empty.style.display = shown ? 'none' : 'block';
    };

    field.addEventListener('input', apply);
    chips.forEach(function (chip) {
      chip.addEventListener('click', function () {
        level = chip.getAttribute('data-level');
        chips.forEach(function (c) { c.setAttribute('aria-pressed', c === chip ? 'true' : 'false'); });
        apply();
      });
    });
    var asked = /[?&]q=([^&]*)/.exec(location.search);
    if (asked) field.value = decodeURIComponent(asked[1].replace(/\+/g, ' '));
    apply();
  }

  // ---------- Where am I in a long page ----------

  // A lesson page's side list marks the lesson on screen.
  var sideLinks = document.querySelectorAll('.doc-nav[data-follow] a[href^="#"]');
  if (sideLinks.length && 'IntersectionObserver' in window) {
    var byId = {};
    sideLinks.forEach(function (a) { byId[a.getAttribute('href').slice(1)] = a; });
    var watch = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (!entry.isIntersecting) return;
        sideLinks.forEach(function (a) { a.classList.remove('here'); });
        var link = byId[entry.target.id];
        if (link) link.classList.add('here');
      });
    }, { rootMargin: '-20% 0px -70% 0px' });
    Object.keys(byId).forEach(function (id) {
      var target = document.getElementById(id);
      if (target) watch.observe(target);
    });
  }

  // ---------- Release notes ----------

  function escape(text) {
    return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  }

  // The few kinds of Markdown the release notes use: headings, nested
  // lists, paragraphs, rules, bold, inline code, links, and pictures on a
  // line of their own.
  function inline(text) {
    var out = escape(text);
    out = out.replace(/`([^`]+)`/g, '<code>$1</code>');
    out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
    out = out.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, function (_, label, url) {
      var safe = /^(https?:|#|\.\.?\/)/.test(url) ? url : '#';
      return '<a href="' + safe + '">' + label + '</a>';
    });
    return out;
  }

  function figure(src, alt) {
    var safe = /^(https:|assets\/)/.test(src) ? src : '';
    if (!safe) return '';
    return '<figure><img src="' + escape(safe) + '" alt="' + escape(alt) + '" loading="lazy" data-zoom>' +
      (alt ? '<figcaption>' + escape(alt) + '</figcaption>' : '') + '</figure>';
  }

  // Pictures for the releases the website has them for, by the section
  // heading they go under. Later releases can carry their own in the notes.
  var ART = {
    'v2026.12.26.0556': {
      'New': ['assets/img/palma-exploded.jpg', 'Exploded view on the palma P8 sample, along Z: the shells, the battery, the board and the screen, in order.'],
      'Faster': ['assets/img/app-main.jpg', 'Edits in the Rendered view change only the part concerned, and the picture stays.']
    },
    'v2026.12.19.1813': {
      'New': ['assets/img/app-box-select.jpg', 'Left to right, a solid blue box takes the parts wholly inside it; right to left, a dashed green box takes every part it touches.']
    },
    'v2026.12.07.0051': {
      'New': ['assets/img/move-material.jpg', 'Move material… on the headphones sample: drag on the part to slide the wood grain, the square sizes it and the circle turns it.'],
      'Better pictures': ['assets/img/hero-drone.jpg', 'An FPV drone in Gel Studio: CAD surfaces at Detail 60, scratched standoffs and a dusty battery strap from the new wear materials, and a floor that takes light from the product.']
    },
    'v2026.11.13.2336': {
      'Open Blender files': ['assets/img/blender-pedal.jpg', 'A guitar pedal in Blender with Cycles and its seven lights (left), and opened in Tequila with Blender’s own lighting (right).'],
      'Lighting and Studios': ['assets/img/studios-seven.jpg', 'One pedal in each of the seven studios: Photo, Dark, Gel, Soft, White Seamless, Flat and Catalogue.'],
      'Materials and library': ['assets/img/materials-new.jpg', 'Sixteen of the 264 new library materials, as the library shows them.'],
      'Viewport and camera': ['assets/img/palma-depth-of-field.jpg', 'The palma P8 at f/1.8: depth of field from the lens’s own opening, rendered in Tequila.']
    },
    'v2026.11.06.0224': {
      'Look at a design in AR, and bring in more kinds of files': ['assets/img/app-usdz.jpg', 'File › Export USDZ for AR, on the perfume bottle sample.'],
      'Rendering': ['assets/img/fibres-printed.jpg', 'A printed velvet: the texture now colours every fibre, in both renderers.'],
      'Materials': ['assets/img/fur-suedes.jpg', 'Fine Suede Sand, Roughout Suede Tobacco and the new Faux Fur Camel, rendered in Cycles through Tequila.']
    },
    'v2026.11.02.1748': {
      'A third sample: the palma P8': ['assets/img/palma-front.jpg', 'The palma P8, the third sample scene: clear lime polycarbonate with its boards seen through the shell.']
    },
    'v2026.11.01.1340': {
      'Wireframe renders': ['assets/img/wireframe.jpg', 'Render wireframe: the headphones as a line drawing, in a second or two.'],
      'Labels and UV layouts': ['assets/img/app-uv.jpg', 'The UV editor, with a part laid out flat and the tools beside it.'],
      'Materials': ['assets/img/fibres.jpg', 'Real fibres: a tennis ball’s fuzz.'],
      'Rendering': ['assets/img/lighting-studio.jpg', 'Light through glass, and lamps reflected in it, rendered in Tequila’s own renderer.']
    },
    'v2026.10.30.1120': {
      'Studio presets': ['assets/img/soft-studio.jpg', 'The headphones in Soft Studio, the preset that comes with Tequila.'],
      'Turntables': ['assets/img/turntable.jpg', 'Six frames of a turntable.'],
      'AI': ['assets/img/app-connect.jpg', 'The Connections window: the AI you use in Tequila, and at the foot the AI apps that can work in it.']
    },
    'v2026.10.20.1656': {
      'Auto Materials 3.0': ['assets/img/materials-sheet.jpg', 'Materials from the library.']
    }
  };

  function illustrate(notes, tag) {
    var art = ART[tag];
    if (!art) return;
    notes.querySelectorAll('h3').forEach(function (h) {
      var pick = art[h.textContent.trim()];
      if (pick) h.insertAdjacentHTML('afterend', figure(pick[0], pick[1]));
    });
  }

  function markdown(source) {
    var lines = source.replace(/\r\n?/g, '\n').split('\n');
    var html = [];
    var paragraph = [];
    var depth = [];
    function flush() {
      if (paragraph.length) { html.push('<p>' + inline(paragraph.join(' ')) + '</p>'); paragraph = []; }
    }
    function closeLists(to) {
      while (depth.length > to) { html.push('</li></ul>'); depth.pop(); }
    }
    lines.forEach(function (line) {
      var item = /^(\s*)[-*] (.*)$/.exec(line);
      var heading = /^(#{1,4}) (.*)$/.exec(line);
      var picture = /^!\[([^\]]*)\]\(([^)\s]+)\)\s*$/.exec(line.trim());
      if (picture) {
        flush(); closeLists(0);
        html.push(figure(picture[2], picture[1]));
      } else if (item) {
        flush();
        var level = Math.floor(item[1].length / 2) + 1;
        if (level > depth.length) {
          while (depth.length < level) { html.push('<ul><li>'); depth.push(level); }
        } else {
          closeLists(level);
          html.push('</li><li>');
        }
        html.push(inline(item[2]));
      } else if (/^\s+\S/.test(line) && depth.length) {
        html.push(' ' + inline(line.trim()));
      } else if (heading) {
        flush(); closeLists(0);
        var n = Math.min(heading[1].length + 1, 4);
        html.push('<h' + n + '>' + inline(heading[2]) + '</h' + n + '>');
      } else if (/^---+\s*$/.test(line)) {
        flush(); closeLists(0);
        html.push('<hr>');
      } else if (!line.trim()) {
        flush(); closeLists(0);
      } else {
        closeLists(0);
        paragraph.push(line.trim());
      }
    });
    flush(); closeLists(0);
    return html.join('');
  }

  var list = document.getElementById('releases');
  if (list) {
    fetch(API + '?per_page=12', { headers: { Accept: 'application/vnd.github+json' } })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.json(); })
      .then(function (releases) {
        releases = releases.filter(function (r) { return !r.draft; });
        list.innerHTML = '';
        releases.forEach(function (release, i) {
          var article = document.createElement('article');
          article.className = 'release' + (i ? ' older' : '');
          article.innerHTML =
            '<header><h2>' + escape(versionOf(release)) + (i ? '' : ' <span class="badge">Newest</span>') + '</h2>' +
            '<time datetime="' + escape(release.published_at || '') + '">' + escape(niceDate(release.published_at)) + '</time>' +
            '<a href="' + escape(release.html_url) + '">Downloads on GitHub <i class="icon" aria-hidden="true"></i></a></header>' +
            '<div class="notes">' + markdown(release.body || 'No notes for this version.') + '</div>' +
            (i ? '<button type="button" class="button button-quiet button-small expand">Show all</button>' : '');
          list.appendChild(article);
          illustrate(article.querySelector('.notes'), release.tag_name);
          var more = article.querySelector('.expand');
          if (more) more.addEventListener('click', function () {
            var open = article.classList.toggle('open');
            more.textContent = open ? 'Show less' : 'Show all';
          });
        });
      })
      .catch(function () {
        list.innerHTML = '<p class="loading">The notes could not be loaded from GitHub just now. Every version and its notes are on the <a href="' + RELEASES + '">Releases page</a>.</p>';
      });
  }
})();
