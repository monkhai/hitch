const tabList = document.querySelector('[role=tablist]');
const tabs = [...tabList.querySelectorAll('[role=tab]')];

function showScreenshot(index, focus = false) {
  for (const [position, tab] of tabs.entries()) {
    const selected = position === index;
    tab.setAttribute('aria-selected', String(selected));
    tab.tabIndex = selected ? 0 : -1;
    document.getElementById(tab.getAttribute('aria-controls')).hidden = !selected;
  }
  if (focus) tabs[index].focus();
}

for (const [index, tab] of tabs.entries()) {
  tab.addEventListener('click', () => showScreenshot(index));
}

tabList.addEventListener('keydown', (event) => {
  const index = tabs.indexOf(event.target);
  const indexByKey = {
    ArrowLeft: (index + tabs.length - 1) % tabs.length,
    ArrowRight: (index + 1) % tabs.length,
    Home: 0,
    End: tabs.length - 1,
  };
  if (!Object.hasOwn(indexByKey, event.key)) return;

  event.preventDefault();
  showScreenshot(indexByKey[event.key], true);
});
tabList.hidden = false;

const copyButton = document.getElementById('copy-commands');
const commands = document.getElementById('install-commands');
const copyStatus = document.getElementById('copy-status');
let resetCopyLabel;

if (navigator.clipboard) {
  copyButton.hidden = false;
  copyButton.addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(commands.textContent);
      copyButton.textContent = 'Copied';
      copyStatus.textContent = 'Install commands copied.';
    } catch {
      const range = document.createRange();
      range.selectNodeContents(commands);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      copyButton.textContent = 'Commands selected';
      copyStatus.textContent = 'Install commands selected. Press Command C to copy.';
    }
    clearTimeout(resetCopyLabel);
    resetCopyLabel = setTimeout(() => {
      copyButton.textContent = 'Copy commands';
      copyStatus.textContent = '';
    }, 2200);
  });
}
