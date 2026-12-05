import {themes as prismThemes} from 'prism-react-renderer';
import type {Config} from '@docusaurus/types';
import type * as Preset from '@docusaurus/preset-classic';

const config: Config = {
  title: 'zenon-rs',
  tagline:
    'Pure-Rust full node and Pillar validator for the Zenon Network of Momentum.',
  favicon: 'img/favicon.svg',

  url: 'https://0x3639.github.io',
  baseUrl: '/zenon-rs/',

  organizationName: '0x3639',
  projectName: 'zenon-rs',

  onBrokenLinks: 'throw',
  onBrokenAnchors: 'warn',

  markdown: {
    mermaid: true,
    hooks: {
      onBrokenMarkdownLinks: 'throw',
    },
  },

  i18n: {
    defaultLocale: 'en',
    locales: ['en'],
  },

  stylesheets: [
    {
      href: 'https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;500;600;700&family=Space+Grotesk:wght@400;500;600;700&display=swap',
      type: 'text/css',
    },
  ],

  themes: ['@docusaurus/theme-mermaid'],

  presets: [
    [
      'classic',
      {
        docs: {
          sidebarPath: './sidebars.ts',
          editUrl: 'https://github.com/0x3639/zenon-rs/tree/main/website/',
          showLastUpdateAuthor: false,
          showLastUpdateTime: false,
        },
        blog: false,
        theme: {
          customCss: './src/css/custom.css',
        },
      } satisfies Preset.Options,
    ],
  ],

  themeConfig: {
    colorMode: {
      defaultMode: 'dark',
      disableSwitch: false,
      respectPrefersColorScheme: true,
    },
    navbar: {
      title: 'zenon-rs',
      logo: {
        alt: 'zenon-rs mark',
        src: 'img/logo.svg',
        width: 28,
        height: 28,
      },
      items: [
        {
          type: 'docSidebar',
          sidebarId: 'docsSidebar',
          position: 'left',
          label: 'Docs',
        },
        {
          to: '/docs/architecture/workspace-dag',
          label: 'Architecture',
          position: 'left',
        },
        {
          to: '/docs/reference/json-rpc-api',
          label: 'RPC & Contracts',
          position: 'left',
        },
        {
          to: '/docs/verification/bend-formal-verification',
          label: 'Verification',
          position: 'left',
        },
        {
          href: 'https://github.com/0x3639/zenon-rs',
          label: 'GitHub',
          position: 'right',
        },
      ],
    },
    footer: {
      style: 'dark',
      links: [
        {
          title: 'Documentation',
          items: [
            {label: 'Overview', to: '/docs/intro'},
            {label: 'Installation', to: '/docs/getting-started/installation'},
            {label: 'Running a Node', to: '/docs/getting-started/running-a-node'},
            {label: 'Pillar Validator', to: '/docs/getting-started/pillar-validator'},
          ],
        },
        {
          title: 'Architecture & Reference',
          items: [
            {label: '16-Crate Workspace DAG', to: '/docs/architecture/workspace-dag'},
            {label: 'Storage & Wire Parity', to: '/docs/architecture/storage-and-wire'},
            {label: 'JSON-RPC & WebSocket API', to: '/docs/reference/json-rpc-api'},
            {label: 'Embedded Contracts', to: '/docs/reference/embedded-contracts'},
          ],
        },
        {
          title: 'Verification & Source',
          items: [
            {
              label: 'Bend 2.0.40 Proofs',
              to: '/docs/verification/bend-formal-verification',
            },
            {
              label: '6-Node Mixed Fuzzing',
              to: '/docs/verification/mixed-testnet-fuzzing',
            },
            {
              label: '0x3639/zenon-rs',
              href: 'https://github.com/0x3639/zenon-rs',
            },
            {
              label: 'zenon-network/go-zenon',
              href: 'https://github.com/zenon-network/go-zenon',
            },
          ],
        },
      ],
      copyright: `zenon-rs · Pure-Rust Network of Momentum implementation · Early Beta`,
    },
    prism: {
      theme: prismThemes.github,
      darkTheme: prismThemes.vsDark,
      additionalLanguages: ['rust', 'bash', 'toml', 'json', 'yaml', 'protobuf'],
    },
    mermaid: {
      theme: {light: 'neutral', dark: 'dark'},
    },
    tableOfContents: {
      minHeadingLevel: 2,
      maxHeadingLevel: 4,
    },
  } satisfies Preset.ThemeConfig,
};

export default config;
