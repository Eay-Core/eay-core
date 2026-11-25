---
title: Brand & Ecosystem
---

# EAY — Brand Identity & Ecosystem

> **Every AI, Yours.**

**EAY** is a pure, standalone brand name — phonetically close to *"AI"*, short, effortless to type in a terminal, and intentionally free from rigid acronyms.

Because **EAY** stands on its own as a brand mark, our messaging focuses directly on user ownership, multi-provider freedom, and a unified local architecture.

---

## Brand Positioning & Taglines

- **Every AI, Yours.** *(Primary Tagline)* — Captures multi-provider power (19 OAuth subscriptions + 70+ API, search, and media providers) with full control in the user's hands.
- **Own Your AI Stack.** — Built for developers and teams who reject vendor lock-in and prefer local-first, self-hosted, BYOK + subscription freedom.
- **One Core. Every AI Tool.** — Explains our technical architecture in five words: one central engine (`eay-core`) powering every AI workspace, CLI, and IDE.
- **AI, On Your Terms.** — Long-horizon positioning as EAY expands beyond coding tools into research, media, and autonomous workflows.

---

## The `eay-*` Product Architecture

Every product in the ecosystem follows a clean, predictable `eay-<slug>` naming convention:

| Slug | Role | Description |
|---|---|---|
| **`eay-core`** | **Core Runtime & Engine** | The brain of the ecosystem (formerly `eay-gateway`). Local Rust daemon and embeddable library handling multi-protocol translation (`/v1/chat/completions`, `/v1/messages`, `/v1/responses`), OAuth & API-key routing, failover, MCP tools, progressive Skills, Agent Teams, and Project Workspaces. |
| **`eay-workspace`** | **Flagship Workspace** | Vibe coding, deep research, and writing studio with live canvas preview, file explorer, Git integration, agent tree visualizer, and interactive follow-up prompts. |
| **`eay-battle`** | **Model Arena** | Side-by-side multi-model comparison and evaluation studio connected directly to `eay-core`. |
| **`eay-*`** | **Future Modules** | Extensible product family (`eay-cli`, `eay-flow`, `eay-studio`, …) — each plugging into the same local `eay-core` daemon and shared `~/.eay-gateway` encrypted store. |

::: info Backward-Compatible Binary & Paths
To keep existing installations, Homebrew services, LaunchAgents, and desktop integrations working without disruption, `eay-core` continues to build the `eay-gateway` daemon executable and uses `~/.eay-gateway` as its default data directory.
:::

---

## Official Brand Mark — EAY Hexagonal Monogram

The official **EAY Hexagonal Monogram** (`/logo.svg`, background-free vector SVG) weaves **E – A – Y** vertically through concentric hexagonal routing conduits.

<div class="logo-options-grid">
  <div class="logo-option-card">
    <img src="/logo.svg" alt="Official EAY Hexagonal Monogram" />
    <h4>EAY Hexagonal Monogram (Official)</h4>
    <p>Background-free geometric <strong>E–A–Y</strong> monogram nested inside concentric hexagonal routing conduits. Built with semantic SVG groups (<code>#eay-letters</code> and <code>#eay-hex-ribs</code>) for dynamic theming.</p>
  </div>
</div>

### Customizing the SVG Mark

Because the letters (`#eay-letters`) and hexagonal conduits (`#eay-hex-ribs`) are separated into semantic SVG groups using `currentColor` and CSS custom properties (`--eay-letters-color`, `--eay-ribs-color`), you can style or theme the mark dynamically without editing the vector paths:

```html
<!-- 1. Default monochrome (transparent background, pure white paths) -->
<img src="/logo.svg" alt="EAY" />

<!-- 2. Custom two-tone theming via CSS variables on inline SVG -->
<svg style="--eay-letters-color: #FFFFFF; --eay-ribs-color: #A78BFA;" viewBox="0 0 100 100">
  <!-- paths from docs/public/logo.svg -->
</svg>
```

In **`eay-workspace`**, the `<EayLogo />` React component exposes first-class props for customization:

```tsx
// Monochrome (adapts automatically to active theme text color)
<EayLogo size={32} />

// Two-tone (white/primary E-A-Y letters + theme accent hexagonal ribs)
<EayLogo size={32} accentRibs />

// Custom hex/CSS colors
<EayLogo size={40} lettersColor="#FFFFFF" ribsColor="#38BDF8" />
```
