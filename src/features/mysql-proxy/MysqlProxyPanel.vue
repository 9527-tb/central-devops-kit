<!--
  MySQL 代理：左侧配置，右侧日志。
  本地以普通 MySQL 监听，上游使用 CA / 客户端证书建立 SSL。
-->
<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { message } from "antdv-next";
import { FolderOpenOutlined } from "@antdv-next/icons";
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
  user: "",
  password: "",
  database: "",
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
const busy = ref(false);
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
    user: String(form.user || ""),
    database: String(form.database || ""),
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
  form.user = cfg.user || "";
  form.database = cfg.database || "";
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
  try {
    await saveMysqlProxyConfig(payload());
    message.success(t("mysqlProxySaved"));
  } catch (e) {
    message.error(String(e));
  }
}

async function onStart() {
  if (!isTauri) {
    message.info(t("mysqlProxyNeedTauri"));
    return;
  }
  busy.value = true;
  try {
    const st = await startMysqlProxy(payload());
    running.value = !!st?.running;
    message.success(t("mysqlProxyStarted"));
  } catch (e) {
    message.error(String(e));
  } finally {
    busy.value = false;
    await refreshStatus();
  }
}

async function onStop() {
  if (!isTauri) return;
  busy.value = true;
  try {
    await stopMysqlProxy();
    running.value = false;
  } catch (e) {
    message.error(String(e));
  } finally {
    busy.value = false;
    await refreshStatus();
  }
}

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
  statusTimer = setInterval(refreshStatus, 1500);
});

onBeforeUnmount(() => {
  unlisten?.();
  if (statusTimer) clearInterval(statusTimer);
});
</script>

<template>
  <section class="settings-panel mysql-proxy-panel">
    <h2>{{ t("mysqlProxyTitle") }}</h2>
    <p class="settings-desc">{{ t("mysqlProxyHint") }}</p>

    <div class="mysql-columns">
    <div class="cfg-group mysql-config-group">
      <div class="cfg-group-h">
        <div>
          <b>{{ t("mysqlProxyConfigGroup") }}</b>
          <span>{{ statusText }}</span>
        </div>
        <div class="mysql-actions">
          <a-button :disabled="running || busy" @click="onSave">{{ t("mysqlProxySave") }}</a-button>
          <a-button type="primary" :loading="busy" :disabled="running" @click="onStart">
            {{ t("mysqlProxyStart") }}
          </a-button>
          <a-button danger :loading="busy" :disabled="!running" @click="onStop">
            {{ t("mysqlProxyStop") }}
          </a-button>
        </div>
      </div>
      <div class="cfg-group-b">
        <div class="mysql-fields">
          <label>
            <span>{{ t("mysqlProxyListenHost") }}</span>
            <a-input v-model:value="form.listenHost" :disabled="running" />
          </label>
          <label>
            <span>{{ t("mysqlProxyListenPort") }}</span>
            <a-input-number v-model:value="form.listenPort" :min="1" :max="65535" :disabled="running" :controls="false" />
          </label>
          <label>
            <span>{{ t("mysqlProxyHost") }}</span>
            <a-input v-model:value="form.host" :disabled="running" placeholder="127.0.0.1" />
          </label>
          <label>
            <span>{{ t("mysqlProxyPort") }}</span>
            <a-input-number v-model:value="form.port" :min="1" :max="65535" :disabled="running" :controls="false" />
          </label>
          <label>
            <span>{{ t("mysqlProxyUser") }}</span>
            <a-input v-model:value="form.user" :disabled="running" autocomplete="off" />
          </label>
          <label>
            <span>{{ t("mysqlProxyPassword") }}</span>
            <a-input-password v-model:value="form.password" :disabled="running" autocomplete="new-password" />
          </label>
          <label>
            <span>{{ t("mysqlProxyDatabase") }}</span>
            <a-input v-model:value="form.database" :disabled="running" />
          </label>
          <label class="mysql-check">
            <a-checkbox v-model:checked="form.upstreamSsl" :disabled="running">{{ t("mysqlProxyUpstreamSsl") }}</a-checkbox>
            <a-checkbox v-model:checked="form.rejectUnauthorized" :disabled="running || !form.upstreamSsl">
              {{ t("mysqlProxyReject") }}
            </a-checkbox>
          </label>
          <label class="mysql-check">
            <a-checkbox v-model:checked="form.iapEnabled" :disabled="running">{{ t("mysqlProxyIapEnabled") }}</a-checkbox>
          </label>
          <label>
            <span>{{ t("mysqlProxyIapVm") }}</span>
            <a-input v-model:value="form.iapVm" :disabled="running || !form.iapEnabled" :placeholder="t('mysqlProxyIapVmPlaceholder')" />
          </label>
          <label>
            <span>{{ t("mysqlProxyIapZone") }}</span>
            <a-input v-model:value="form.iapZone" :disabled="running || !form.iapEnabled" :placeholder="t('mysqlProxyIapZonePlaceholder')" />
          </label>
          <label>
            <span>{{ t("mysqlProxyIapProject") }}</span>
            <a-input v-model:value="form.iapProject" :disabled="running || !form.iapEnabled" :placeholder="t('mysqlProxyIapProjectPlaceholder')" />
          </label>
          <label>
            <span>{{ t("mysqlProxyTunnelPort") }}</span>
            <a-input-number v-model:value="form.tunnelLocalPort" :min="1" :max="65535" :disabled="running || !form.iapEnabled" :controls="false" :placeholder="t('mysqlProxyTunnelPortPlaceholder')" />
          </label>
          <label class="mysql-span">
            <span>{{ t("mysqlProxyCa") }}</span>
            <div class="mysql-path">
              <a-input v-model:value="form.sslCa" :disabled="running" placeholder="/path/to/server-ca.pem" />
              <a-button :disabled="running" @click="browse('sslCa')"><FolderOpenOutlined /></a-button>
            </div>
          </label>
          <label class="mysql-span">
            <span>{{ t("mysqlProxyCert") }}</span>
            <div class="mysql-path">
              <a-input v-model:value="form.sslCert" :disabled="running" placeholder="/path/to/client-cert.pem" />
              <a-button :disabled="running" @click="browse('sslCert')"><FolderOpenOutlined /></a-button>
            </div>
          </label>
          <label class="mysql-span">
            <span>{{ t("mysqlProxyKey") }}</span>
            <div class="mysql-path">
              <a-input v-model:value="form.sslKey" :disabled="running" placeholder="/path/to/client-key.pem" />
              <a-button :disabled="running" @click="browse('sslKey')"><FolderOpenOutlined /></a-button>
            </div>
          </label>
        </div>
        <p class="cfg-hint mysql-note">{{ t("mysqlProxyCredHint") }}</p>
      </div>
    </div>

    <div class="cfg-group mysql-log-group">
      <div class="cfg-group-h">
        <div>
          <b>{{ t("mysqlProxyLogGroup") }}</b>
          <span>{{ t("mysqlProxyLogGroupSub") }}</span>
        </div>
        <a-button size="small" @click="onClear">{{ t("mysqlProxyClearLog") }}</a-button>
      </div>
      <div class="cfg-group-b mysql-log-b">
        <div ref="logEl" class="mysql-log" role="log" aria-live="polite">
          <p v-if="!logs.length" class="mysql-log-empty">{{ t("mysqlProxyLogEmpty") }}</p>
          <p
            v-for="(line, index) in logs"
            :key="index"
            class="mysql-log-line"
            :class="line.tone ? `is-${line.tone}` : ''"
          >{{ line.time }}  {{ line.text }}</p>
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
.mysql-actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  justify-content: flex-end;
}
.mysql-columns {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: stretch;
  gap: 10px;
}
.mysql-config-group {
  flex: 0 0 350px;
  width: 350px;
  min-width: 350px;
  max-width: 350px;
  margin-bottom: 0;
  display: flex;
  flex-direction: column;
  overflow: auto;
}
.mysql-fields {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.mysql-fields label {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}
.mysql-fields label > span {
  font-size: 12px;
  font-weight: 600;
  color: var(--ink-strong);
}
.mysql-fields :deep(.ant-input-number) {
  width: 100%;
}
.mysql-check {
  justify-content: flex-end;
  gap: 6px;
}
.mysql-path {
  display: flex;
  gap: 6px;
}
.mysql-note {
  margin: 8px 0 0;
}
.mysql-log-group {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 180px;
  display: flex;
  flex-direction: column;
  margin-bottom: 0;
}
.mysql-log-b {
  flex: 1;
  min-height: 0;
  display: flex;
  padding: 8px;
}
.mysql-log {
  flex: 1;
  min-height: 140px;
  overflow: auto;
  margin: 0;
  padding: 12px 14px;
  border: 1px solid #1c2430;
  border-radius: var(--radius);
  background: #12181f;
  color: #d7e0ea;
  font-family: "IBM Plex Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 12px;
  line-height: 1.55;
}
.mysql-log-empty,
.mysql-log-line {
  margin: 0;
  white-space: pre-wrap;
  word-break: break-word;
}
.mysql-log-empty { color: #8b98a8; }
.mysql-log-line.is-ok { color: #86efac; }
.mysql-log-line.is-warn { color: #ffd27a; }
.mysql-log-line.is-error { color: #ffb4b4; }
</style>
