import { reactive } from "vue";

// 切换页面后仍保留启动进度，避免重复启动。
export const operation = reactive({
  kind: "",
  iap: false,
  error: "",
  startedAt: 0,
});
