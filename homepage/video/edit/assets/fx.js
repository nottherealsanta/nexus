// Small deterministic motion helpers shared by the scenes.
// Called while each scene builds its paused timeline; no timers, no randomness.

window.nxTitleIn = function (tl, sel, at) {
  tl.fromTo(
    sel + " .word",
    { opacity: 0, filter: "blur(10px)" },
    { opacity: 1, filter: "blur(0px)", duration: 0.17, ease: "power4.out", stagger: 0.068 },
    at
  );
};

window.nxTitleOut = function (tl, sel, at) {
  tl.to(
    sel + " .word",
    { opacity: 0, filter: "blur(7px)", duration: 0.16, ease: "power2.in", stagger: 0.045 },
    at
  );
};

window.nxWinIn = function (tl, sel, at, y, scale, dur) {
  tl.fromTo(
    sel,
    { opacity: 0, y: y == null ? 42 : y, scale: scale == null ? 0.972 : scale },
    { opacity: 1, y: 0, scale: 1, duration: dur == null ? 0.58 : dur, ease: "power4.out" },
    at
  );
};

window.nxTitleRise = function (tl, sel, at) {
  tl.fromTo(
    sel + " .word",
    { opacity: 0, y: 38, filter: "blur(6px)" },
    { opacity: 1, y: 0, filter: "blur(0px)", duration: 0.32, ease: "power4.out", stagger: 0.06 },
    at
  );
};

window.nxTitleSlam = function (tl, sel, at) {
  tl.fromTo(
    sel + " .word",
    { opacity: 0, scale: 1.16, transformOrigin: "0% 100%" },
    { opacity: 1, scale: 1, duration: 0.26, ease: "expo.out", stagger: 0.055 },
    at
  );
};

window.nxWinSlide = function (tl, sel, at, dx) {
  tl.fromTo(
    sel,
    { opacity: 0, x: dx == null ? 120 : dx, scale: 0.982 },
    { opacity: 1, x: 0, scale: 1, duration: 0.55, ease: "power4.out" },
    at
  );
};
