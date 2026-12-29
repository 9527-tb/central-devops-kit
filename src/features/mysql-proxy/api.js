/**
 * MySQL 代理 IPC。
 */

import { invokeSafe } from "../../api/tauri.js";

export async function loadMysqlProxyConfig() {
  return invokeSafe("mysql_proxy_load_config");
}

export async function saveMysqlProxyConfig(config) {
  return invokeSafe("mysql_proxy_save_config", { config });
}

export async function startMysqlProxy(config) {
  return invokeSafe("mysql_proxy_start", { config });
}

export async function stopMysqlProxy() {
  return invokeSafe("mysql_proxy_stop");
}

export async function mysqlProxyStatus() {
  return invokeSafe("mysql_proxy_status");
}

export async function mysqlProxyLogs() {
  return invokeSafe("mysql_proxy_logs");
}

export async function clearMysqlProxyLogs() {
  return invokeSafe("mysql_proxy_clear_logs");
}
