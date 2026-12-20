(() => {
  const toggle = document.querySelector(".nav-toggle");
  const nav = document.querySelector(".primary-nav");

  const closeNav = () => {
    if (!toggle || !nav) return;
    toggle.setAttribute("aria-expanded", "false");
    nav.classList.remove("is-open");
  };

  if (toggle && nav) {
    toggle.addEventListener("click", () => {
      const open = toggle.getAttribute("aria-expanded") === "true";
      toggle.setAttribute("aria-expanded", String(!open));
      nav.classList.toggle("is-open", !open);
    });

    nav.addEventListener("click", (event) => {
      if (event.target instanceof Element && event.target.closest("a")) closeNav();
    });

    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape") closeNav();
    });

    window.addEventListener("resize", () => {
      if (window.innerWidth > 900) closeNav();
    });
  }

  // Handbook sidebar: mobile contents toggle and active-section highlighting.
  const tocToggle = document.querySelector(".handbook-toc-toggle");
  const sidebar = document.querySelector(".handbook-sidebar");

  const closeSidebar = () => {
    if (!tocToggle || !sidebar) return;
    tocToggle.setAttribute("aria-expanded", "false");
    sidebar.classList.remove("is-open");
  };

  if (tocToggle && sidebar) {
    tocToggle.addEventListener("click", () => {
      const open = tocToggle.getAttribute("aria-expanded") === "true";
      tocToggle.setAttribute("aria-expanded", String(!open));
      sidebar.classList.toggle("is-open", !open);
    });

    sidebar.addEventListener("click", (event) => {
      if (event.target instanceof Element && event.target.closest("a")) closeSidebar();
    });

    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape") closeSidebar();
    });

    window.addEventListener("resize", () => {
      if (window.innerWidth > 980) closeSidebar();
    });
  }

  const tocLinks = Array.from(document.querySelectorAll(".handbook-nav a[href^='#']"));
  const tocTargets = tocLinks
    .map((link) => ({ link, target: document.getElementById(link.getAttribute("href").slice(1)) }))
    .filter((item) => item.target);

  if (tocTargets.length) {
    let ticking = false;

    const updateActive = () => {
      ticking = false;
      let current = tocTargets[0].link;
      const atBottom =
        window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 4;
      if (atBottom) {
        current = tocTargets[tocTargets.length - 1].link;
      } else {
        for (const item of tocTargets) {
          if (item.target.getBoundingClientRect().top <= 140) current = item.link;
        }
      }
      tocLinks.forEach((link) => link.classList.toggle("is-active", link === current));
    };

    const requestUpdate = () => {
      if (ticking) return;
      ticking = true;
      window.requestAnimationFrame(updateActive);
    };

    window.addEventListener("scroll", requestUpdate, { passive: true });
    window.addEventListener("resize", requestUpdate);
    window.addEventListener("hashchange", requestUpdate);
    updateActive();
  }

  document.querySelectorAll(".copy-button").forEach((button) => {
    button.addEventListener("click", async () => {
      const target = document.getElementById(button.dataset.copyTarget);
      if (!target) return;
      const text = target.textContent.trim();
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(text);
        } else {
          const area = document.createElement("textarea");
          area.value = text;
          area.setAttribute("readonly", "");
          area.style.position = "fixed";
          area.style.opacity = "0";
          document.body.appendChild(area);
          area.select();
          document.execCommand("copy");
          area.remove();
        }
        const original = button.textContent;
        button.textContent = "Copied";
        button.classList.add("is-copied");
        window.setTimeout(() => {
          button.textContent = original;
          button.classList.remove("is-copied");
        }, 1600);
      } catch {
        button.textContent = "Select & copy";
      }
    });
  });
})();
