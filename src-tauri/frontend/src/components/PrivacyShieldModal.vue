<script setup lang="ts">
import { ref, watch } from 'vue';
import { cinemaApi, type HwdecMode, type PrivacyStatusView } from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
  status: PrivacyStatusView;
}>();

const emit = defineEmits<{
  close: [];
  updated: [status: PrivacyStatusView];
  toast: [message: string];
}>();

const hwdec = ref<HwdecMode>('auto-safe');
const bossKey = ref('Alt+X');
const idleMinutes = ref(0);
const currentPin = ref('');
const newPin = ref('');

watch(
  () => props.visible,
  async (open) => {
    if (!open) return;
    currentPin.value = '';
    newPin.value = '';
    bossKey.value = props.status.bossKey || 'Alt+X';
    idleMinutes.value = props.status.idleLockMinutes || 0;
    try {
      const [st, mode] = await Promise.all([
        cinemaApi.privacyStatus(),
        cinemaApi.getHwdecMode(),
      ]);
      emit('updated', st);
      bossKey.value = st.bossKey || 'Alt+X';
      idleMinutes.value = st.idleLockMinutes || 0;
      if (mode) hwdec.value = mode;
    } catch (err) {
      emit('toast', String(err));
    }
  },
  { immediate: true },
);

async function saveHwdec() {
  try {
    const effective = await cinemaApi.setHwdecMode(hwdec.value);
    hwdec.value = effective;
    emit('toast', `GPU 硬解模式已设为 ${effective}（新打开视频生效）`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveBossKey() {
  try {
    const st = await cinemaApi.privacySetBossKey(bossKey.value);
    emit('updated', st);
    bossKey.value = st.bossKey;
    emit('toast', `全局老板键已更新为 ${st.bossKey}`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function triggerBossNow() {
  emit('close');
  await cinemaApi.privacyBossToggle();
}

async function savePin() {
  try {
    const st = await cinemaApi.privacySetPin(currentPin.value || null, newPin.value || '');
    currentPin.value = '';
    newPin.value = '';
    emit('updated', st);
    emit('toast', st.pinEnabled ? 'PIN 应用锁已更新' : 'PIN 应用锁已关闭');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveIdleLock() {
  try {
    const clamped = Math.max(0, Math.min(240, Number(idleMinutes.value) || 0));
    const st = await cinemaApi.privacySetIdleMinutes(clamped);
    emit('updated', st);
    idleMinutes.value = st.idleLockMinutes;
    emit('toast', clamped > 0 ? `空闲 ${clamped} 分钟后自动锁定` : '已关闭空闲自动锁定');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function lockNow() {
  emit('close');
  try {
    const st = await cinemaApi.privacyLock();
    emit('updated', st);
  } catch (err) {
    emit('toast', String(err));
  }
}
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal modal-top" @click.self="emit('close')">
      <div class="modal-card storage-card">
        <h3>安全、隐私与硬件解码</h3>

        <section class="storage-sec">
          <div class="storage-sec-head">
            <span class="storage-sec-title">GPU 硬件解码（libmpv）</span>
            <span class="storage-sec-note">开启后显著降低 4K 与多屏同播 CPU 占用（新打开视频生效）</span>
          </div>
          <div class="storage-actions" style="align-items: center">
            <select v-model="hwdec" class="select">
              <option value="auto-safe">自动安全硬解（推荐 · auto-safe）</option>
              <option value="d3d11va">Direct3D 11 硬解（d3d11va）</option>
              <option value="nvdec">NVIDIA NVDEC（nvdec）</option>
              <option value="vulkan">Vulkan 硬解（vulkan）</option>
              <option value="no">纯软解（no）</option>
            </select>
            <button class="btn primary" type="button" @click="saveHwdec">应用硬解</button>
          </div>
        </section>

        <section class="storage-sec">
          <div class="storage-sec-head">
            <span class="storage-sec-title">全局老板键（Boss Key）</span>
            <span class="storage-sec-note">毫秒级全路静音暂停 + 隐藏所有窗口到系统托盘</span>
          </div>
          <div class="storage-actions" style="align-items: center">
            <input
              v-model="bossKey"
              class="dir-input"
              type="text"
              spellcheck="false"
              placeholder="例如 Alt+X 或 Ctrl+Shift+H"
              style="flex: 1; margin: 0"
            />
            <button class="btn primary" type="button" @click="saveBossKey">保存快捷键</button>
            <button class="btn ghost" type="button" @click="triggerBossNow">立即隐身</button>
          </div>
        </section>

        <section class="storage-sec">
          <div class="storage-sec-head">
            <span class="storage-sec-title">PIN 应用锁</span>
            <span class="storage-sec-note">
              {{
                status.pinEnabled
                  ? '已启用 PIN 锁（密钥/Cookie 已由 Windows 凭据管理器加密托管）'
                  : '当前未启用（密钥/Cookie 已由 Windows 凭据管理器加密托管）'
              }}
            </span>
          </div>
          <div class="pin-grid">
            <input
              v-model="currentPin"
              class="dir-input"
              type="password"
              inputmode="numeric"
              maxlength="8"
              placeholder="当前 PIN（已启用时必填）"
            />
            <input
              v-model="newPin"
              class="dir-input"
              type="password"
              inputmode="numeric"
              maxlength="8"
              placeholder="新 PIN（4-8位数字，留空则关闭）"
            />
          </div>
          <div class="storage-actions" style="align-items: center; margin-top: 8px">
            <button class="btn primary" type="button" @click="savePin">保存 PIN</button>
            <label class="field" style="margin-left: auto">
              <span>空闲锁定(分钟)</span>
              <input
                v-model.number="idleMinutes"
                class="select"
                type="number"
                min="0"
                max="240"
                style="width: 74px"
              />
            </label>
            <button class="btn" type="button" @click="saveIdleLock">保存</button>
            <button
              class="btn ghost"
              type="button"
              :disabled="!status.pinEnabled"
              @click="lockNow"
            >
              立即锁定
            </button>
          </div>
        </section>

        <div class="modal-actions">
          <button class="btn ghost" type="button" @click="emit('close')">关闭</button>
        </div>
      </div>
    </div>
  </Transition>
</template>
