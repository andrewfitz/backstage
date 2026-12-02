const marker = document.getElementById('marker');
const counter = document.getElementById('counter');
let count = 0;
let audioContext;
let toneEnd = 0;

document.getElementById('increment').addEventListener('click', () => {
  count += 1;
  counter.value = 'Counter: ' + count;
  counter.setAttribute('aria-label', counter.value);
  marker.classList.toggle('alternate', count % 2 === 1);
});

document.getElementById('open-dialog').addEventListener('click', () => {
  document.getElementById('fixture-dialog').showModal();
});

document.getElementById('open-window').addEventListener('click', () => {
  window.open('second.html');
});

document.getElementById('play-tone').addEventListener('click', async () => {
  audioContext ??= new AudioContext();
  await audioContext.resume();

  const start = audioContext.currentTime;
  if (start < toneEnd) return;

  toneEnd = start + 0.2;
  const oscillator = audioContext.createOscillator();
  const gain = audioContext.createGain();
  oscillator.frequency.value = 440;
  gain.gain.setValueAtTime(0, start);
  gain.gain.linearRampToValueAtTime(0.1, start + 0.005);
  gain.gain.setValueAtTime(0.1, toneEnd - 0.005);
  gain.gain.linearRampToValueAtTime(0, toneEnd);
  oscillator.connect(gain);
  gain.connect(audioContext.destination);
  oscillator.onended = () => {
    oscillator.disconnect();
    gain.disconnect();
  };
  oscillator.start(start);
  oscillator.stop(toneEnd);
});
