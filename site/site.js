(function () {
  var live = document.getElementById("live");
  function say(msg) { if (live) { live.textContent = ""; setTimeout(function () { live.textContent = msg; }, 30); } }

  document.querySelectorAll("button.copy[data-copy-from]").forEach(function (btn) {
    var label = btn.textContent;
    btn.addEventListener("click", function () {
      var src = document.getElementById(btn.getAttribute("data-copy-from"));
      var text = src.textContent.replace(/^\n+|\s+$/g, "");
      function ok() {
        btn.textContent = "Copied"; say("Copied to clipboard");
        setTimeout(function () { btn.textContent = label; }, 1800);
      }
      function fail() {
        btn.textContent = "Press ⌘C"; say("Couldn't copy automatically. Select the text and press Command C.");
        var r = document.createRange(); r.selectNodeContents(src);
        var s = window.getSelection(); s.removeAllRanges(); s.addRange(r);
        setTimeout(function () { btn.textContent = label; }, 2600);
      }
      if (navigator.clipboard && window.isSecureContext) {
        navigator.clipboard.writeText(text).then(ok, fail);
      } else {
        var ta = document.createElement("textarea"); ta.value = text; ta.style.position = "fixed"; ta.style.opacity = "0";
        document.body.appendChild(ta); ta.select();
        var done = false; try { done = document.execCommand("copy"); } catch (e) {}
        ta.remove(); done ? ok() : fail();
      }
    });
  });

  // Fade the right edge of a terminal while there is more to scroll to.
  document.querySelectorAll(".termwrap").forEach(function (w) {
    var pre = w.querySelector("pre");
    function check() { w.classList.toggle("more", pre.scrollWidth - pre.clientWidth - pre.scrollLeft > 4); }
    pre.addEventListener("scroll", check, { passive: true });
    window.addEventListener("resize", check);
    check();
  });
})();
