<!--
  MySQL 代理：左侧配置，右侧日志。
  本地以普通 MySQL 监听，上游使用 CA / 客户端证书建立 SSL。
-->
<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { message } from "antdv-next";
import { DatabaseOutlined, FileTextOutlined, FolderOpenOutlined, LoadingOutlined } from "@antdv-next/icons";
import { operation } from "./operation.js";
import {
  clearMysqlProxyLogs,
  loadMysqlProxyConfig,
  mysqlProxyLogs,
  mysqlProxyStatus,
  saveMysqlProxyConfig,
  startMysqlProxy,
  stopMysqlProxy,
} from "./api.js";
import { isTauri } from "../../api/tauri.js";
import { createTranslator } from "../../i18n/index.js";
import { locale } from "../../stores/settings.js";

const t = createTranslator(locale);
const form = reactive({
  listenHost: "127.0.0.1",
  listenPort: null,
  host: "",
  port: null,
  sslCa: "",
  sslCert: "",
  sslKey: "",
  rejectUnauthorized: true,
  upstreamSsl: true,
  iapEnabled: false,
  iapVm: "",
  iapZone: "",
  iapProject: "",
  tunnelLocalPort: null,
});
const running = ref(false);
const starting = computed(() => operation.kind === "starting");
const stopping = computed(() => operation.kind === "stopping");
const busy = computed(() => !!operation.kind);
const locked = computed(() => running.value || busy.value);
const now = ref(Date.now());
const elapsed = computed(() =>
  operation.startedAt ? Math.max(0, Math.floor((now.value - operation.startedAt) / 1000)) : 0,
);
const startingTitle = computed(() =>
  t(operation.iap ? "mysqlProxyStartingIap" : "mysqlProxyStarting"),
);
const stateLabel = computed(() => {
  if (starting.value) return startingTitle.value;
  if (stopping.value) return t("mysqlProxyStopping");
  return running.value ? t("mysqlProxyStateRunning") : t("mysqlProxyStopped");
});
const logs = ref([]);
const logEl = ref(null);
let unlisten = null;
let statusTimer = null;

const statusText = computed(() =>
  running.value
    ? t("mysqlProxyRunning", {
        listen: `${form.listenHost}:${form.listenPort}`,
        remote: `${form.host}:${form.port}`,
      })
    : t("mysqlProxyStopped"),
);

function payload() {
  return {
    listenHost: String(form.listenHost || "").trim(),
    listenPort: Number(form.listenPort) || 0,
    host: String(form.host || "").trim(),
    port: Number(form.port) || 0,
    sslCa: String(form.sslCa || "").trim(),
    sslCert: String(form.sslCert || "").trim(),
    sslKey: String(form.sslKey || "").trim(),
    rejectUnauthorized: !!form.rejectUnauthorized,
    upstreamSsl: !!form.upstreamSsl,
    iapEnabled: !!form.iapEnabled,
    iapVm: String(form.iapVm || "").trim(),
    iapZone: String(form.iapZone || "").trim(),
    iapProject: String(form.iapProject || "").trim(),
    tunnelLocalPort: Number(form.tunnelLocalPort) || 0,
  };
}

function applyConfig(cfg) {
  if (!cfg || typeof cfg !== "object") return;
  form.listenHost = cfg.listenHost || "";
  form.listenPort = cfg.listenPort || null;
  form.host = cfg.host || "";
  form.port = cfg.port || null;
  form.sslCa = cfg.sslCa || "";
  form.sslCert = cfg.sslCert || "";
  form.sslKey = cfg.sslKey || "";
  form.rejectUnauthorized = cfg.rejectUnauthorized !== false;
  form.upstreamSsl = cfg.upstreamSsl !== false;
  form.iapEnabled = !!cfg.iapEnabled;
  form.iapVm = cfg.iapVm || "";
  form.iapZone = cfg.iapZone || "";
  form.iapProject = cfg.iapProject || "";
  form.tunnelLocalPort = cfg.tunnelLocalPort || null;
}

function pushLog(line) {
  if (!line) return;
  logs.value.push({
    time: line.time || "",
    tone: line.tone || "out",
    text: line.text || "",
  });
  if (logs.value.length > 800) logs.value.splice(0, logs.value.length - 800);
  nextTick(() => {
    if (logEl.value) logEl.value.scrollTop = logEl.value.scrollHeight;
  });
}

async function refreshStatus() {
  if (!isTauri) return;
  try {
    const st = await mysqlProxyStatus();
    running.value = !!st?.running;
  } catch {
    /* ignore */
  }
}

async function browse(field) {
  if (!isTauri) {
    message.info(t("mysqlProxyNeedTauri"));
    return;
  }
  const { open } = await import("@tauri-apps/plugin-dialog");
  const selected = await open({
    multiple: false,
    directory: false,
    title: t("mysqlProxyPickFile"),
    filters: [{ name: "PEM", extensions: ["pem", "crt", "key", "cer"] }],
  });
  if (typeof selected === "string" && selected) form[field] = selected;
}

async function onSave() {
  if (!isTauri) {
    message.info(t("mysqlProxyNeedTauri"));
    return;
  }
  if (operation.kind) return;
  operation.kind = "saving";
  try {
    await saveMysqlProxyConfig(payload());
    message.success(t("mysqlProxySaved"));
  } catch (e) {
    message.error(String(e));
  } finally {
    operation.kind = "";
  }
}

async function onStart() {
  if (!isTauri) {
    message.info(t("mysqlProxyNeedTauri"));
    return;
  }
  if (operation.kind || running.value) return;
  const config = payload();
  operation.kind = "starting";
  operation.iap = !!config.iapEnabled;
  operation.error = "";
  operation.startedAt = Date.now();
  now.value = operation.startedAt;
  try {
    // 先让页面渲染启动提示，再调用后端。
    await nextTick();
    await new Promise((resolve) => setTimeout(resolve, 30));
    const st = await startMysqlProxy(config);
    running.value = !!st?.running;
    message.success(t("mysqlProxyStarted"));
  } catch (e) {
    operation.error = String(e);
    message.error(String(e));
  } finally {
    await refreshStatus();
    operation.kind = "";
  }
}

async function onStop() {
  if (!isTauri || operation.kind) return;
  operation.kind = "stopping";
  try {
    await stopMysqlProxy();
    running.value = false;
  } catch (e) {
    message.error(String(e));
  } finally {
    await refreshStatus();
    operation.kind = "";
  }
}

watch(
  () => operation.kind,
  (kind) => {
    now.value = Date.now();
    if (!kind) refreshStatus();
  },
);

async function onClear() {
  logs.value = [];
  if (isTauri) {
    try {
      await clearMysqlProxyLogs();
    } catch {
      /* ignore */
    }
  }
}

onMounted(async () => {
  if (!isTauri) return;
  try {
    applyConfig(await loadMysqlProxyConfig());
    const history = await mysqlProxyLogs();
    logs.value = Array.isArray(history) ? history : [];
    await refreshStatus();
  } catch (e) {
    message.error(String(e));
  }
  const { listen } = await import("@tauri-apps/api/event");
  unlisten = await listen("mysql-proxy-log", (event) => pushLog(event.payload));
});

const elapsedTimer = setInterval(() => {
  if (starting.value) now.value = Date.now();
}, 500);

onMounted(() => {
  if (!isTauri) return;
  statusTimer = setInterval(refreshStatus, 1500);
});

onBeforeUnmount(() => {
  unlisten?.();
  if (statusTimer) clearInterval(statusTimer);
  clearInterval(elapsedTimer);
});
</script>

<template>
  <section class="settings-panel mysql-proxy-panel">
    <header class="mysql-page-header">
      <div class="mysql-page-icon"><DatabaseOutlined /></div>
      <div class="mysql-page-heading">
        <h2>{{ t("mysqlProxyTitle") }}</h2>
        <p class="settings-desc">{{ t("mysqlProxyHint") }}</p>
      </div>
      <span class="mysql-status" :class="{ 'is-running': running, 'is-pending': starting || stopping }">
        <LoadingOutlined v-if="starting || stopping" spin />
        <i v-else class="mysql-status-dot"></i>
        {{ stateLabel }}
      </span>
    </header>

    <div v-if="starting || stopping" class="mysql-progress" role="status" aria-live="polite">
      <LoadingOutlined class="mysql-progress-icon" spin />
      <div class="mysql-progress-text">
        <b>{{ stopping ? t("mysqlProxyStopping") : startingTitle }}</b>
        <span v-if="starting">{{ t(operation.iap ? "mysqlProxyStartingIapHint" : "mysqlProxyStartingHint") }}</span>
      </div>
      <span v-if="starting" class="mysql-elapsed">{{ t("mysqlProxyWaitingSeconds", { seconds: elapsed }) }}</span>
    </div>
    <div v-else-if="operation.error" class="mysql-progress is-error" role="alert">
      <div class="mysql-progress-text">
        <b>{{ t("mysqlProxyStartFailed") }}</b>
        <span>{{ operation.error }}</span>
      </div>
    </div>

    <div class="mysql-columns">
      <div class="cfg-group mysql-config-group">
        <div class="cfg-group-h mysql-panel-header">
          <div class="mysql-panel-heading">
            <b>{{ t("mysqlProxyConfigGroup") }}</b>
            <span>{{ starting || stopping ? stateLabel : statusText }}</span>
          </div>
        </div>
        <div class="mysql-config-body">
          <section class="mysql-section">
            <h3 class="mysql-section-title">{{ t("mysqlProxySectionLocal") }}</h3>
            <div class="mysql-fields">
            <label>
              <span>{{ t("mysqlProxyListenHost") }}</span>
              <a-input v-model:value="form.listenHost" :disabled="locked" />
            </label>
            <label>
              <span>{{ t("mysqlProxyListenPort") }}</span>
              <a-input-number v-model:value="form.listenPort" :min="1" :max="65535" :disabled="locked" :controls="false" />
            </label>
            </div>
          </section>
          <section class="mysql-section">
            <h3 class="mysql-section-title">{{ t("mysqlProxySectionDatabase") }}</h3>
            <div class="mysql-fields">
            <label>
              <span>{{ t("mysqlProxyHost") }}</span>
              <a-input v-model:value="form.host" :disabled="locked" placeholder="127.0.0.1" />
            </label>
            <label>
              <span>{{ t("mysqlProxyPort") }}</span>
              <a-input-number v-model:value="form.port" :min="1" :max="65535" :disabled="locked" :controls="false" />
            </label>
            </div>
          </section>
          <section class="mysql-section">
            <h3 class="mysql-section-title">{{ t("mysqlProxySectionIap") }}</h3>
            <div class="mysql-fields">
            <div class="mysql-toggle">
              <span>{{ t("mysqlProxyIapEnabled") }}</span>
              <a-switch v-model:checked="form.iapEnabled" size="small" :disabled="locked" :aria-label="t('mysqlProxyIapEnabled')" />
            </div>
            <label>
              <span>{{ t("mysqlProxyIapVm") }}</span>
              <a-input v-model:value="form.iapVm" :disabled="locked || !form.iapEnabled" :placeholder="t('mysqlProxyIapVmPlaceholder')" />
            </label>
            <label>
              <span>{{ t("mysqlProxyIapZone") }}</span>
              <a-input v-model:value="form.iapZone" :disabled="locked || !form.iapEnabled" :placeholder="t('mysqlProxyIapZonePlaceholder')" />
            </label>
            <label>
              <span>{{ t("mysqlProxyIapProject") }}</span>
              <a-input v-model:value="form.iapProject" :disabled="locked || !form.iapEnabled" :placeholder="t('mysqlProxyIapProjectPlaceholder')" />
            </label>
            <label>
              <span>{{ t("mysqlProxyTunnelPort") }}</span>
              <a-input-number v-model:value="form.tunnelLocalPort" :min="1" :max="65535" :disabled="locked || !form.iapEnabled" :controls="false" :placeholder="t('mysqlProxyTunnelPortPlaceholder')" />
            </label>
            </div>
          </section>
          <section class="mysql-section">
            <h3 class="mysql-section-title">{{ t("mysqlProxySectionSsl") }}</h3>
            <div class="mysql-fields">
            <div class="mysql-toggle">
              <span>{{ t("mysqlProxyUpstreamSsl") }}</span>
              <a-switch v-model:checked="form.upstreamSsl" size="small" :disabled="locked" :aria-label="t('mysqlProxyUpstreamSsl')" />
            </div>
            <div class="mysql-toggle">
              <span>{{ t("mysqlProxyReject") }}</span>
              <a-switch v-model:checked="form.rejectUnauthorized" size="small" :disabled="locked || !form.upstreamSsl" :aria-label="t('mysqlProxyReject')" />
            </div>
            <label class="mysql-file">
              <span>{{ t("mysqlProxyCa") }}</span>
              <div class="mysql-path">
              <a-input v-model:value="form.sslCa" :disabled="locked" placeholder="/path/to/server-ca.pem" />
              <a-button :disabled="locked" :title="t('mysqlProxyPickFile')" :aria-label="t('mysqlProxyPickFile')" @click="browse('sslCa')"><FolderOpenOutlined /></a-button>
            </div>
            </label>
            <label class="mysql-file">
              <span>{{ t("mysqlProxyCert") }}</span>
              <div class="mysql-path">
              <a-input v-model:value="form.sslCert" :disabled="locked" placeholder="/path/to/client-cert.pem" />
              <a-button :disabled="locked" :title="t('mysqlProxyPickFile')" :aria-label="t('mysqlProxyPickFile')" @click="browse('sslCert')"><FolderOpenOutlined /></a-button>
            </div>
            </label>
            <label class="mysql-file">
              <span>{{ t("mysqlProxyKey") }}</span>
              <div class="mysql-path">
              <a-input v-model:value="form.sslKey" :disabled="locked" placeholder="/path/to/client-key.pem" />
              <a-button :disabled="locked" :title="t('mysqlProxyPickFile')" :aria-label="t('mysqlProxyPickFile')" @click="browse('sslKey')"><FolderOpenOutlined /></a-button>
            </div>
            </label>
            </div>
          </section>
        </div>
        <div class="mysql-actions">
          <a-button :loading="operation.kind === 'saving'" :disabled="locked" @click="onSave">{{ t("mysqlProxySave") }}</a-button>
          <a-button type="primary" :loading="starting" :disabled="locked" @click="onStart">
            {{ t("mysqlProxyStart") }}
          </a-button>
          <a-button danger :loading="stopping" :disabled="!running || busy" @click="onStop">
            {{ t("mysqlProxyStop") }}
          </a-button>
        </div>
      </div>

      <div class="cfg-group mysql-log-group">
        <div class="cfg-group-h mysql-panel-header">
          <div class="mysql-panel-heading">
            <b>{{ t("mysqlProxyLogGroup") }}</b>
            <span>{{ t("mysqlProxyLogGroupSub") }}</span>
          </div>
          <div class="mysql-log-actions">
            <span class="mysql-log-count">{{ t("mysqlProxyLogCount", { count: logs.length }) }}</span>
            <a-button size="small" :disabled="!logs.length" @click="onClear">{{ t("mysqlProxyClearLog") }}</a-button>
          </div>
        </div>
        <div class="mysql-log-b">
          <div ref="logEl" class="mysql-log" role="log" aria-live="polite">
            <div v-if="!logs.length" class="mysql-log-empty">
              <FileTextOutlined class="mysql-empty-icon" />
              <span>{{ t("mysqlProxyLogEmpty") }}</span>
            </div>
            <div
              v-for="(line, index) in logs"
              :key="index"
              class="mysql-log-line"
              :class="line.tone ? 'is-' + line.tone : ''"
            >
              <time class="mysql-log-time">{{ line.time }}</time>
              <span class="mysql-log-text">{{ line.text }}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.mysql-proxy-panel {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.mysql-page-header {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 12px;
  flex-shrink: 0;
}
.mysql-page-icon {
  width: 34px;
  height: 34px;
  flex: 0 0 34px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--line);
  border-radius: calc(var(--radius) + 2px);
  background: var(--teal-soft);
  color: var(--teal);
  font-size: 17px;
}
.mysql-page-heading { flex: 1; min-width: 0; }
.mysql-page-heading h2 { margin: 0 0 3px; font-size: 16px; color: var(--ink-strong); }
.mysql-page-heading .settings-desc { margin: 0; font-size: 12px; }
.mysql-status {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
  padding: 4px 10px;
  border: 1px solid var(--line);
  border-radius: 999px;
  background: var(--panel);
  color: var(--muted);
  font-size: 12px;
  font-weight: 500;
}
.mysql-status-dot { width: 6px; height: 6px; border-radius: 50%; background: currentColor; }
.mysql-status.is-running { color: var(--teal); background: var(--teal-soft); border-color: var(--line-hover); }
.mysql-status.is-pending { color: #a16207; background: #fff8e6; border-color: #f1dfb5; }
.mysql-progress {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-shrink: 0;
  margin-bottom: 12px;
  padding: 10px 12px;
  border: 1px solid var(--line-hover);
  border-radius: var(--radius);
  background: var(--teal-soft);
  color: var(--ink-strong);
}
.mysql-progress-icon { color: var(--teal); font-size: 17px; flex-shrink: 0; }
.mysql-progress-text { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.mysql-progress-text b { font-size: 12px; font-weight: 600; }
.mysql-progress-text span { font-size: 12px; color: var(--ink-soft); overflow-wrap: anywhere; white-space: pre-wrap; }
.mysql-progress.is-error { background: #fff5f5; border-color: #efcaca; }
.mysql-progress.is-error .mysql-progress-text b { color: #b42318; }
.mysql-progress.is-error .mysql-progress-text { user-select: text; -webkit-user-select: text; max-height: 100px; overflow: auto; }
.mysql-elapsed { flex-shrink: 0; font-size: 11px; color: var(--muted); font-variant-numeric: tabular-nums; }

.mysql-columns {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: stretch;
  gap: 12px;
}
.mysql-config-group {
  flex: 0 0 350px;
  width: 350px;
  min-width: 350px;
  max-width: 350px;
  margin-bottom: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.mysql-panel-header { min-height: 48px; padding: 9px 12px; flex-shrink: 0; }
.mysql-panel-heading { min-width: 0; flex: 1; }
.mysql-panel-heading b { font-size: 13px; color: var(--ink-strong); }
.mysql-panel-heading > span { margin-top: 2px; font-size: 11px; overflow-wrap: anywhere; }
.mysql-config-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  background: var(--surface-muted);
}
.mysql-section {
  flex-shrink: 0;
  padding: 11px 12px 12px;
  border: 1px solid var(--line-soft);
  border-radius: var(--radius);
  background: var(--panel);
}
.mysql-section-title {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 0 0 11px;
  font-size: 12px;
  line-height: 18px;
  font-weight: 700;
  color: var(--ink-strong);
}
.mysql-section-title::before {
  content: "";
  width: 3px;
  height: 12px;
  border-radius: 2px;
  background: var(--teal);
}
.mysql-fields { display: flex; flex-direction: column; gap: 10px; }
.mysql-fields label {
  display: grid;
  grid-template-columns: 116px minmax(0, 1fr);
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.mysql-fields label > span,
.mysql-toggle > span {
  font-size: 12px;
  line-height: 1.35;
  font-weight: 500;
  color: var(--ink-soft);
  overflow-wrap: anywhere;
}
.mysql-fields label.mysql-file {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 5px;
}
.mysql-fields :deep(.ant-input-number) { width: 100%; }
.mysql-toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-height: 32px;
  padding: 5px 8px;
  border-radius: var(--radius);
  background: var(--surface-muted);
}
.mysql-toggle :deep(.ant-switch) { flex-shrink: 0; }
.mysql-path { display: flex; gap: 6px; min-width: 0; }
.mysql-path > :first-child { flex: 1; min-width: 0; }
.mysql-path :deep(.ant-btn) { flex-shrink: 0; }
.mysql-actions {
  display: grid;
  grid-template-columns: 1.3fr 1fr 1fr;
  gap: 8px;
  flex-shrink: 0;
  padding: 10px 12px;
  border-top: 1px solid var(--line-soft);
  background: var(--panel);
}
.mysql-actions > * { width: 100%; margin: 0; }
.mysql-log-group {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 180px;
  display: flex;
  flex-direction: column;
  margin-bottom: 0;
}
.mysql-log-actions { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
.mysql-log-actions .mysql-log-count {
  margin: 0;
  padding: 2px 7px;
  border-radius: 10px;
  background: var(--panel);
  color: var(--muted);
  font-size: 11px;
}
.mysql-log-b { flex: 1; min-height: 0; display: flex; padding: 10px; }
.mysql-log {
  flex: 1;
  min-width: 0;
  min-height: 140px;
  overflow: auto;
  margin: 0;
  padding: 8px 0;
  border: 1px solid #1c2430;
  border-radius: var(--radius);
  background: #12181f;
  color: #d7e0ea;
  font-family: "IBM Plex Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 12px;
  line-height: 1.65;
  user-select: text;
  -webkit-user-select: text;
}
.mysql-log-empty {
  height: 100%;
  min-height: 120px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  color: #8b98a8;
  font-family: "IBM Plex Sans", "Noto Sans SC", system-ui, sans-serif;
}
.mysql-empty-icon { font-size: 24px; opacity: 0.55; }
.mysql-log-line { display: flex; align-items: flex-start; gap: 12px; margin: 0; padding: 3px 14px; }
.mysql-log-line:hover { background: rgba(255, 255, 255, 0.04); }
.mysql-log .mysql-log-time { flex: 0 0 auto; color: #7f8d9e; }
.mysql-log-text { min-width: 0; white-space: pre-wrap; overflow-wrap: anywhere; }
.mysql-log-line.is-ok { color: #86efac; }
.mysql-log-line.is-warn { color: #ffd27a; }
.mysql-log-line.is-error { color: #ffb4b4; }
</style>
