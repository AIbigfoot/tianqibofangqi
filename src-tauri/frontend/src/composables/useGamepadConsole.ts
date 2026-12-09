/**
 * F10 主机大屏模式与播放页原生手柄支持（Gamepad API · Xbox / DualSense / Switch Pro）。
 *
 * 映射规则：
 * - 十字键 / 左摇杆 → ArrowUp / ArrowDown / ArrowLeft / ArrowRight（支持按住连发）
 * - A (0) → Enter（确认 / 播放）
 * - B (1) → Escape（返回 / 收起）
 * - X (2) → Space（播放 / 暂停）
 * - LB (4) / RB (5) → ArrowLeft / ArrowRight（快退 / 快进）
 * - Start / Menu (9) → F10（切换主机大屏模式）
 */

export function startGamepadConsoleLoop(): () => void {
  let rafId = 0;
  let stopped = false;
  const lastPressed = new Map<string, number>();

  const REPEAT_DELAY_MS = 380;
  const REPEAT_RATE_MS = 140;
  const STICK_DEADZONE = 0.55;

  function fireKey(key: string) {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key,
        bubbles: true,
        cancelable: true,
      }),
    );
  }

  function handleAction(id: string, active: boolean, key: string, allowRepeat: boolean, now: number) {
    const prev = lastPressed.get(id);
    if (!active) {
      if (prev !== undefined) lastPressed.delete(id);
      return;
    }
    if (prev === undefined) {
      lastPressed.set(id, now);
      fireKey(key);
      return;
    }
    if (allowRepeat && now - prev >= REPEAT_DELAY_MS) {
      lastPressed.set(id, now - (REPEAT_DELAY_MS - REPEAT_RATE_MS));
      fireKey(key);
    }
  }

  function hasConnectedPad(): boolean {
    const pads = navigator.getGamepads ? navigator.getGamepads() : [];
    for (let i = 0; i < pads.length; i += 1) {
      if (pads[i]?.connected) return true;
    }
    return false;
  }

  function stopLoop() {
    if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    lastPressed.clear();
  }

  function ensureLoop() {
    if (stopped || rafId) return;
    if (hasConnectedPad()) {
      rafId = requestAnimationFrame(tick);
    }
  }

  function tick() {
    if (stopped) return;
    const pads = navigator.getGamepads ? navigator.getGamepads() : [];
    const now = performance.now();
    let anyConnected = false;

    for (let i = 0; i < pads.length; i += 1) {
      const pad = pads[i];
      if (!pad || !pad.connected) continue;
      anyConnected = true;
      const btn = (idx: number) => !!pad.buttons[idx]?.pressed;
      const axX = pad.axes[0] ?? 0;
      const axY = pad.axes[1] ?? 0;

      handleAction(`p${i}:up`, btn(12) || axY < -STICK_DEADZONE, 'ArrowUp', true, now);
      handleAction(`p${i}:down`, btn(13) || axY > STICK_DEADZONE, 'ArrowDown', true, now);
      handleAction(`p${i}:left`, btn(14) || axX < -STICK_DEADZONE, 'ArrowLeft', true, now);
      handleAction(`p${i}:right`, btn(15) || axX > STICK_DEADZONE, 'ArrowRight', true, now);

      handleAction(`p${i}:a`, btn(0), 'Enter', false, now);
      handleAction(`p${i}:b`, btn(1), 'Escape', false, now);
      handleAction(`p${i}:x`, btn(2), ' ', false, now);
      handleAction(`p${i}:lb`, btn(4), 'ArrowLeft', true, now);
      handleAction(`p${i}:rb`, btn(5), 'ArrowRight', true, now);
      handleAction(`p${i}:start`, btn(9), 'F10', false, now);
      break;
    }

    if (!anyConnected) {
      stopLoop();
      return;
    }
    rafId = requestAnimationFrame(tick);
  }

  const onConnected = () => ensureLoop();
  const onDisconnected = () => {
    if (!hasConnectedPad()) stopLoop();
  };

  window.addEventListener('gamepadconnected', onConnected);
  window.addEventListener('gamepaddisconnected', onDisconnected);
  ensureLoop();

  return () => {
    stopped = true;
    stopLoop();
    window.removeEventListener('gamepadconnected', onConnected);
    window.removeEventListener('gamepaddisconnected', onDisconnected);
  };
}
