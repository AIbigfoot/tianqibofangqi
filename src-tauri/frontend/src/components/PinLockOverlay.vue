<script setup lang="ts">
import { nextTick, ref, watch } from 'vue';
import { cinemaApi } from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  unlocked: [];
}>();

const pin = ref('');
const errorMsg = ref('');
const busy = ref(false);
const inputRef = ref<HTMLInputElement | null>(null);

watch(
  () => props.visible,
  async (show) => {
    if (show) {
      pin.value = '';
      errorMsg.value = '';
      await nextTick();
      inputRef.value?.focus();
    }
  },
  { immediate: true },
);

async function submitUnlock() {
  const val = pin.value.trim();
  if (!val || busy.value) return;
  busy.value = true;
  errorMsg.value = '';
  try {
    const ok = await cinemaApi.privacyVerifyPin(val);
    if (ok) {
      pin.value = '';
      emit('unlocked');
    } else {
      errorMsg.value = 'PIN 码不正确，请重试';
      inputRef.value?.select();
    }
  } catch (err) {
    errorMsg.value = String(err);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <Transition name="cinema-fade">
    <div
      v-if="visible"
      class="pin-lock-overlay"
      role="dialog"
      aria-modal="true"
      aria-label="应用已锁定"
    >
      <div class="pin-lock-card">
        <div class="pin-lock-icon" style="display:flex;justify-content:center">
          <svg viewBox="0 0 64 64" width="44" height="44" fill="none">
            <rect x="2" y="2" width="60" height="60" rx="15" fill="#111318" />
            <path d="M16 48V18C16 16.9 16.9 16 18 16H22.2L42 40.5V28H48V46C48 47.1 47.1 48 46 48H41.8L22 23.5V48H16Z" fill="#F8FAFC" />
            <circle cx="45" cy="18.5" r="5" fill="#EF4444" />
          </svg>
        </div>
        <h3>Nior 已锁定</h3>
        <p class="muted">请输入 4–8 位 PIN 码解锁继续观看</p>
        <input
          ref="inputRef"
          v-model="pin"
          class="dir-input pin-unlock-input"
          type="password"
          inputmode="numeric"
          maxlength="8"
          placeholder="输入 PIN 码"
          @keydown.enter="submitUnlock"
        />
        <div v-if="errorMsg" class="pin-unlock-err">{{ errorMsg }}</div>
        <button
          class="btn primary"
          type="button"
          :disabled="busy"
          style="width: 100%; margin-top: 12px"
          @click="submitUnlock"
        >
          {{ busy ? '验证中…' : '解锁' }}
        </button>
      </div>
    </div>
  </Transition>
</template>
