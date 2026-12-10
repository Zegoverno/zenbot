<script lang="ts">
  // An MCP App an agent's tool call opened, drawn inline in the chat where the call is (ChatGPT and
  // Claude do the same): the plugin's own `ui://` view in `PluginFrame` (slot `chat`), sent the call's
  // arguments and result, as wide as the chat column and as tall as the view asks (its size-changed
  // notices) up to CHAT_MAX_HEIGHT, then it scrolls inside. Its own tool calls go through the same
  // authenticated relay as any plugin UI, attributed to this chat's session. Each card is its own frame.
  // A card from a connector (`card.server`, any MCP server) is the same frame with less trust
  // (PluginFrame.svelte): no side panel, and its caption names the connector.
  import type { AppCard } from './api.ts';
  import { app } from './app.svelte.ts';
  import PluginFrame from './PluginFrame.svelte';
  import { plugins, showPanel } from './plugins.svelte.ts';
  import { CHAT_MAX_HEIGHT } from './frame.ts';

  let { card }: { card: AppCard } = $props();
  const plugin = $derived(card.plugin ? plugins.list.find((p) => p.name === card.plugin) : undefined);
  const title = $derived(plugin?.title || card.plugin || card.server || '');
  // Until the view reports its size, a modest frame; then what it asks for, within the cap.
  let asked = $state(0);
  const height = $derived(asked ? Math.min(Math.ceil(asked), CHAT_MAX_HEIGHT) : 160);
</script>

<figure class="appcard" data-app-card={card.plugin ?? card.server} data-app-kind={card.server ? 'connector' : 'plugin'} data-uri={card.uri}>
  <figcaption>
    <span class="t">{title}</span>
    {#if card.server}<span class="via">connector</span>{/if}
    {#if plugin?.enabled && card.plugin && !app.narrow}
      <button class="side" title="Open this in the side panel" onclick={() => showPanel(card.plugin!, card.uri, title, card.arguments, card.result)}>Open in side panel</button>
    {/if}
  </figcaption>
  {#if card.server}
    <div class="host" style:height="{height}px"><PluginFrame server={card.server} ui={card.uri} pane="side" slot="chat" {title} input={card.arguments} result={card.result} onsize={(h) => (asked = h)} /></div>
  {:else if plugin?.enabled && card.plugin}
    <div class="host" style:height="{height}px"><PluginFrame plugin={card.plugin} ui={card.uri} pane="side" slot="chat" {title} input={card.arguments} result={card.result} onsize={(h) => (asked = h)} /></div>
  {:else if plugins.loaded}
    <p class="gone">{plugin ? `The ${title} plugin is turned off.` : `The ${card.plugin} plugin isn't installed.`} Its board can't be shown here.</p>
  {/if}
</figure>

<style>
  .appcard { margin: 0; border: 1px solid var(--faint); border-radius: 14px; background: var(--paper); overflow: hidden; min-width: 0; }
  figcaption { display: flex; align-items: center; justify-content: space-between; gap: 10px; padding: 5px 12px; font-size: 12px; color: var(--dim); border-bottom: 1px solid var(--faint); background: var(--soft); }
  .t { min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .via { margin-left: auto; font-size: 11px; color: var(--dim); }
  .side { font-size: 12px; color: var(--dim); padding: 2px 8px; border-radius: 99px; border: 1px solid var(--faint); white-space: nowrap; }
  .side:hover { color: var(--ink); border-color: var(--dim); }
  .host { width: 100%; min-height: 0; transition: height 0.12s ease-out; }
  .gone { margin: 0; padding: 12px 14px; font-size: 13px; color: var(--dim); }
</style>
