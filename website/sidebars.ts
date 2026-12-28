import type {SidebarsConfig} from '@docusaurus/plugin-content-docs';

const sidebars: SidebarsConfig = {
  docsSidebar: [
    {
      type: 'doc',
      id: 'intro',
      label: 'Overview',
    },
    {
      type: 'category',
      label: 'Getting Started',
      collapsed: false,
      items: [
        'getting-started/installation',
        'getting-started/running-a-node',
        'getting-started/pillar-validator',
        'getting-started/local-devnet',
      ],
    },
    {
      type: 'category',
      label: 'Architecture',
      collapsed: false,
      items: [
        'architecture/workspace-dag',
        'architecture/storage-and-wire',
        'architecture/concurrency-and-ownership',
        'architecture/p2p-and-sporks',
      ],
    },
    {
      type: 'category',
      label: 'Reference',
      collapsed: false,
      items: [
        'reference/json-rpc-api',
        'reference/embedded-contracts',
        'reference/cli-and-config',
        'reference/plasma-setvars',
      ],
    },
    {
      type: 'category',
      label: 'Verification & Testing',
      collapsed: false,
      items: [
        'verification/golden-vectors',
        'verification/bend-formal-verification',
        'verification/mixed-testnet-fuzzing',
      ],
    },
  ],
};

export default sidebars;
