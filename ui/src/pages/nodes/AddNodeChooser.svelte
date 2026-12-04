<script lang="ts">
  // "What is it to this server?": the first step of adding a node, as four choices. Until the add
  // wizard replaces it, each choice opens the dialog that already pairs that relation (a code to
  // paste, a code to hand out, the cluster dialog, the dashboards list in Settings).
  import { RELATION_HINT, RELATION_WORD, type Relation } from '../../lib/nodes';
  import ChoiceCards, { type Card } from '../../lib/components/ChoiceCards.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import AddNodeDialog from '../cluster/AddNodeDialog.svelte';
  import AddPeerDialog from '../link/AddPeerDialog.svelte';
  import ConnectDialog from '../link/ConnectDialog.svelte';

  let {
    open = $bindable(false),
    clustered,
    taken,
  }: {
    open: boolean;
    /** This server has a `cluster` section. */
    clustered: boolean;
    /** Ids of the nodes that exist, per direction. */
    taken: { upstream: string[]; downstream: string[]; neighbor: string[] };
  } = $props();

  const cards: Card[] = (['upstream', 'downstream', 'neighbor', 'managed'] as Relation[]).map((r) => ({
    value: r,
    title: RELATION_WORD[r],
    text: RELATION_HINT[r],
  }));

  let connect = $state(false);
  let peer = $state(false);
  let neighbor = $state(false);
  let chosen = $state<string | undefined>(undefined);

  function pick(value: string) {
    open = false;
    chosen = undefined;
    if (value === 'upstream') connect = true;
    else if (value === 'downstream') peer = true;
    else if (value === 'neighbor') {
      if (clustered) neighbor = true;
      else connect = true;
    } else window.location.hash = '#/settings/system';
  }
</script>

<Modal title="Add node" bind:open>
  <p class="lead">What is it to this server?</p>
  <ChoiceCards {cards} bind:value={chosen} label="What the new node is to this server" onpick={pick} />
</Modal>

<ConnectDialog bind:open={connect} taken={taken.upstream} />
<AddPeerDialog bind:open={peer} taken={taken.downstream} />
<AddNodeDialog bind:open={neighbor} taken={taken.neighbor} />

<style>
  .lead {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
</style>
