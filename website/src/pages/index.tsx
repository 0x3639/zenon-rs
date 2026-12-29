import type {ReactNode} from 'react';
import Link from '@docusaurus/Link';
import Layout from '@theme/Layout';
import styles from './index.module.css';

interface DocCard {
  index: string;
  title: string;
  desc: string;
  to: string;
  cta: string;
}

const CARDS: DocCard[] = [
  {
    index: '01 · SETUP',
    title: 'Quick Start & Node Operations',
    desc: 'Build znnd, devnet-keygen, plasma-setvars, genesishash, and libznn from source. Sync Zenon mainnet or configure a Pillar validator.',
    to: '/docs/getting-started/installation',
    cta: 'Install & run →',
  },
  {
    index: '02 · DAG',
    title: '16-Crate Workspace Architecture',
    desc: 'Explore the strictly acyclic Layer -1–9.5 hierarchy (15 production crates + dev-only zenon-testkit, 15 direct dependencies) that the Go node was ported into.',
    to: '/docs/architecture/workspace-dag',
    cta: 'View architecture →',
  },
  {
    index: '03 · PARITY',
    title: 'Storage, Wire & P2P Sporks',
    desc: 'Purpose-built zenon-store (redb + HeightLog), goleveldb Batch.Dump PatchHash parity, stack-safe Protobuf/RLP, and live DevP2P → P2P-A cutover at Libp2pSpork.',
    to: '/docs/architecture/storage-and-wire',
    cta: 'Inspect specs →',
  },
  {
    index: '04 · API',
    title: 'JSON-RPC, WebSocket & Contracts',
    desc: 'Full HTTP (35997) and WebSocket (35998) RPC reference across ledger, stats, and all 12 embedded NoM contracts.',
    to: '/docs/reference/json-rpc-api',
    cta: 'Browse API →',
  },
  {
    index: '05 · PROOFS',
    title: 'Bend 2.0.40 + Lean 4.34.0 Verification',
    desc: '307 machine-checked protocol laws across 11 suites, 250 witnessed mutants, and 48 transient source-overlay node faults.',
    to: '/docs/verification/bend-formal-verification',
    cta: 'Explore proofs →',
  },
  {
    index: '06 · FUZZING',
    title: '6-Node Mixed-Validator Fuzzing',
    desc: 'Three go-zenon-v1 and three zenon-rs Pillars in one network: spork ladder, ABI fuzzing, double-spends, a hostile peer, and 3v3 competing reorgs.',
    to: '/docs/verification/mixed-testnet-fuzzing',
    cta: 'Run the testbed →',
  },
];

export default function Home(): ReactNode {
  return (
    <Layout
      title="zenon-rs · Pure-Rust Network of Momentum Node"
      description="Pure-Rust full node and Pillar validator implementation of the Zenon Network of Momentum, matching go-zenon-v1 byte for byte.">
      <main className={styles.page}>
        {/* Hero Card */}
        <section className={styles.heroCard}>
          <div className={styles.heroTop}>
            <span className="znn-chip znn-chip-ok">
              <span className="znn-dot" />
              EARLY BETA · go-zenon-v1 5bc3368 PARITY
            </span>
            <span className="znn-chip znn-chip-wait">PURE RUST · REDB + HEIGHTLOG</span>
            <span className="znn-chip znn-chip-pink">
              307 BEND LAWS · LEAN VERIFIED
            </span>
          </div>

          <div className={styles.heroMain}>
            <div>
              <h1 className={styles.heroTitle}>
                Zenon Network of Momentum,{' '}
                <span className={styles.heroAccent}>rebuilt in Rust.</span>
              </h1>
              <p className={styles.heroSub}>
                <strong>zenon-rs</strong> does what{' '}
                <code>go-zenon-v1</code> does, in a strictly acyclic 16-crate Rust
                workspace—delivering byte-identical wire, storage-hash, VM, and
                spork parity with zero <code>unsafe</code> in the node core.
              </p>
              <div className={styles.heroActions}>
                <Link className={styles.btnPrimary} to="/docs/intro">
                  Read the Docs
                </Link>
                <Link
                  className={styles.btnSecondary}
                  to="/docs/getting-started/installation">
                  Build znnd
                </Link>
                <Link
                  className={styles.btnSecondary}
                  href="https://github.com/0x3639/zenon-rs">
                  GitHub ↗
                </Link>
              </div>
            </div>

            <div className={styles.termCard}>
              <div className={styles.termHd}>
                <span>QUICKSTART · RUST 1.90+</span>
                <span>ZNND</span>
              </div>
              <pre className={styles.termBody}>
                <code>
                  <span className={styles.termComment}>
                    # Build full node &amp; validator daemon
                  </span>
                  {'\n'}
                  <span className={styles.termPrompt}>$ </span>
                  git clone https://github.com/0x3639/zenon-rs.git{'\n'}
                  <span className={styles.termPrompt}>$ </span>
                  cd zenon-rs &amp;&amp; cargo build --release --locked{'\n\n'}
                  <span className={styles.termComment}>
                    # Sync Zenon mainnet in an isolated zenon-store data dir
                  </span>
                  {'\n'}
                  <span className={styles.termPrompt}>$ </span>
                  ./target/release/znnd --data ~/.znn-rs{'\n\n'}
                  <span className={styles.termComment}>
                    # Query frontier momentum via HTTP JSON-RPC
                  </span>
                  {'\n'}
                  <span className={styles.termPrompt}>$ </span>
                  curl -s localhost:35997 -H &apos;Content-Type:
                  application/json&apos; -d &apos;
                  {`{"jsonrpc":"2.0","id":1,"method":"ledger.getFrontierMomentum","params":[]}`}
                  &apos;
                </code>
              </pre>
            </div>
          </div>
        </section>

        {/* Telemetry Metric Strip */}
        <section className={styles.stripCard} aria-label="Verification metrics">
          <div className={styles.stat}>
            <span className={styles.statLabel}>Workspace</span>
            <span className={`${styles.statValue} ${styles.statZnn}`}>
              16 Crates
            </span>
          </div>
          <div className={styles.stat}>
            <span className={styles.statLabel}>Mainnet Synced</span>
            <span className={styles.statValue}>14.9M</span>
          </div>
          <div className={styles.stat}>
            <span className={styles.statLabel}>Formal Laws</span>
            <span className={`${styles.statValue} ${styles.statQsr}`}>
              307 Laws
            </span>
          </div>
          <div className={styles.stat}>
            <span className={styles.statLabel}>Mutants Caught</span>
            <span className={`${styles.statValue} ${styles.statZnn}`}>
              250 / 250
            </span>
          </div>
          <div className={styles.stat}>
            <span className={styles.statLabel}>Contracts / Sporks</span>
            <span className={styles.statValue}>12 / 8</span>
          </div>
          <div className={styles.stat}>
            <span className={styles.statLabel}>Core Unsafe</span>
            <span className={`${styles.statValue} ${styles.statPink}`}>0</span>
          </div>
        </section>

        {/* Documentation Navigation Cards */}
        <section className={styles.grid}>
          {CARDS.map((card) => (
            <Link key={card.to} className={styles.card} to={card.to}>
              <div className={styles.cardHd}>
                <span>{card.title}</span>
                <span className={styles.cardTag}>{card.index}</span>
              </div>
              <div className={styles.cardBd}>
                <p className={styles.cardDesc}>{card.desc}</p>
                <span className={styles.cardLink}>{card.cta}</span>
              </div>
            </Link>
          ))}
        </section>

        {/* Verification Matrix Card */}
        <section className={styles.matrixCard}>
          <div className={styles.cardHd}>
            <span>Differential &amp; Formal Verification Matrix</span>
            <span className={styles.cardTag}>4 LAYERS OF PROOF</span>
          </div>
          <table className={styles.matrixTable}>
            <thead>
              <tr>
                <th>Layer</th>
                <th>Scope</th>
                <th>Result</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Live Mainnet Parity</td>
                <td>
                  Genesis-to-tip sync (14.9M momentums), then the same
                  JSON-RPC questions to <code>go-zenon-v1</code>
                </td>
                <td className={styles.mono}>279,839 answers · 0 diffs</td>
                <td>
                  <span className="znn-chip znn-chip-ok">PASS</span>
                </td>
              </tr>
              <tr>
                <td>Golden-Vector Oracle</td>
                <td>
                  14 deterministic JSON vector suites generated from{' '}
                  <code>go-zenon-v1</code>
                </td>
                <td className={styles.mono}>14 / 14 suites byte-exact</td>
                <td>
                  <span className="znn-chip znn-chip-ok">PASS</span>
                </td>
              </tr>
              <tr>
                <td>Bend 2.0.40 + Lean 4.34.0</td>
                <td>
                  11 protocol rule suites + transient source-overlay node
                  faults
                </td>
                <td className={styles.mono}>
                  307 laws · 250 mutants · 48 faults
                </td>
                <td>
                  <span className="znn-chip znn-chip-ok">ALL PROOFS CHECK</span>
                </td>
              </tr>
              <tr>
                <td>6-Node Mixed Adversarial Fuzzing</td>
                <td>
                  3 <code>go-zenon-v1</code> + 3 Rust Pillars across 11 phases:
                  live sporks, ABI fuzz, hostile peer, SIGKILL, 3v3 competing
                  reorgs, sync from the other kind
                </td>
                <td className={styles.mono}>107,651 answers · 187 attacks · 0 diffs</td>
                <td>
                  <span className="znn-chip znn-chip-ok">PASS</span>
                </td>
              </tr>
            </tbody>
          </table>
        </section>
      </main>
    </Layout>
  );
}
