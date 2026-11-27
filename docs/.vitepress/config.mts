import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'eay-core',
  description: 'Every AI, Yours. One local, OpenAI- and Anthropic-compatible runtime for all your AI subscriptions, API keys, agents, and tools.',
  base: process.env.DOCS_BASE || '/',
  appearance: 'force-dark',
  head: [
    ['link', { rel: 'icon', href: '/logo.svg' }],
    ['meta', { name: 'theme-color', content: '#050505' }],
  ],
  themeConfig: {
    logo: '/logo.svg',
    siteTitle: 'eay-core',
    nav: [
      { text: 'Home', link: '/' },
      { text: 'Brand', link: '/brand' },
      { text: 'Getting Started', link: '/getting-started' },
      {
        text: 'Guides',
        items: [
          { text: 'Brand & Ecosystem', link: '/brand' },
          { text: 'Integrations', link: '/integrations' },
          { text: 'Project Tasks', link: '/tasks' },
          { text: 'Routing & Failover', link: '/routing' },
          { text: 'Providers & Logins', link: '/providers' },
          { text: 'Configuration', link: '/configuration' },
        ],
      },
      {
        text: 'Reference',
        items: [
          { text: 'HTTP API', link: '/api' },
          { text: 'Architecture', link: '/architecture' },
          { text: 'Core Library', link: '/core' },
          { text: 'Development', link: '/development' },
          { text: 'Changelog', link: '/changelog' },
        ],
      },
    ],
    sidebar: [
      {
        text: 'Overview',
        items: [
          { text: 'Brand & Ecosystem', link: '/brand' },
          { text: 'Quick Start', link: '/getting-started' },
          { text: 'Integrations', link: '/integrations' },
          { text: 'Configuration', link: '/configuration' },
        ],
      },
      {
        text: 'Core Features',
        items: [
          { text: 'Project Tasks & Tickets', link: '/tasks' },
          { text: 'Routing & Auto Modes', link: '/routing' },
          { text: 'Supported Providers', link: '/providers' },
          { text: 'Provider Roadmap', link: '/roadmap' },
        ],
      },
      {
        text: 'Technical Reference',
        items: [
          { text: 'HTTP & Admin API', link: '/api' },
          { text: 'Architecture & Storage', link: '/architecture' },
          { text: 'Core Library (Rust)', link: '/core' },
          { text: 'Development & Testing', link: '/development' },
          { text: 'Changelog', link: '/changelog' },
        ],
      },
    ],
    socialLinks: [
      { icon: 'github', link: 'https://github.com/Eay-Core/eay-core' },
    ],
    footer: {
      message: 'Every AI, Yours. Released under the MIT License.',
      copyright: 'Copyright © 2026 EAY contributors',
    },
    search: {
      provider: 'local',
    },
  },
})
