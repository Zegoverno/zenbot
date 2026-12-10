<script lang="ts">
  // A running MCP tool call's progress line (live `mcp_progress`) and task state (`mcp_task`), under
  // the chat's "working" row. A server may report a total (a bar) or only a count and a message.
  import { gaugeText, type Gauge } from './chat/model.ts';
  let { g }: { g: Gauge } = $props();
  const t = $derived(gaugeText(g));
</script>

<div class="gauge" data-mcp-gauge={g.tool} role="status">
  <span class="gt">{g.server}: {g.tool}</span>
  {#if t.pct !== null}<span class="bar" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(t.pct)}><i style:width="{t.pct}%"></i></span>{/if}
  {#if t.text}<span class="gm" data-gauge-text>{t.text}</span>{/if}
  {#if t.task}<span class="gk" data-gauge-task>{t.task}</span>{/if}
</div>

<style>
  .gauge { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 2px 12px 6px 34px; font-size: 12px; color: var(--dim); min-width: 0; }
  .gt { font-family: var(--mono); font-size: 11.5px; }
  .bar { flex: 0 1 140px; min-width: 60px; height: 5px; border-radius: 99px; background: var(--faint); overflow: hidden; }
  .bar i { display: block; height: 100%; background: var(--accent); transition: width 0.2s ease-out; }
  .gm { overflow-wrap: anywhere; }
  .gk { padding: 0 7px; border: 1px solid var(--faint); border-radius: 99px; font-size: 11px; }
</style>
