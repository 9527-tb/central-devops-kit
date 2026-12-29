<!--
  MySQL 代理页。
-->
<script setup>
import MysqlProxyPanel from "../features/mysql-proxy/MysqlProxyPanel.vue";
import "../styles/settings-layout.css";
</script>

<template>
  <div class="settings-page">
    <main class="settings-main mysql-proxy-main">
      <MysqlProxyPanel />
    </main>
  </div>
</template>

<style scoped>
.mysql-proxy-main {
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
</style>
