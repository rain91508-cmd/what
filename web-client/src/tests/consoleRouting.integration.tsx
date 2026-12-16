import React from 'react';
import { createRoot } from 'react-dom/client';
import { I18nProvider } from '../i18n';
import { MessageWindow } from '../components/MessageWindow';
import { DebugWindow } from '../components/DebugWindow';
import { debugSession } from '../modules/debug/debugSession';
import type { ConsoleLogLine } from '../modules/sim/projectService';
import type { DebugLayoutProportions } from '../modules/debug/layout';
import type { DebugFrame } from '../modules/debug/protocol';
import type { DebugWatchpoint } from '../modules/debug/watchpoint';

const output = document.querySelector<HTMLElement>('#results')!;
function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function run(): Promise<void> {
  const mount = document.createElement('div');
  mount.style.cssText = 'width: 1600px; height: 700px; display: flex; gap: 12px;';
  document.body.appendChild(mount);
  const root = createRoot(mount);
  const savedOrder = localStorage.getItem('what-msg-tab-order');
  localStorage.setItem('what-msg-tab-order', JSON.stringify(['compile', 'simulate', 'shell']));
  const consoleLines: ConsoleLogLine[] = [
    ...Array.from({ length: 80 }, (_, index): ConsoleLogLine => ({
      stream: 'stdout', text: `older synthesis output ${index + 1}`, kind: 'toolbar', runId: 5,
    })),
    { stream: 'stdout', text: 'compile flow output', kind: 'compile', runId: 1 },
    { stream: 'stdout', text: 'simulate flow output', kind: 'simulate', runId: 2 },
    { stream: 'stderr', text: 'toolbar flow failed', kind: 'toolbar', runId: 3 },
    { stream: 'stdout', text: 'UART: hello from Debug', kind: 'debug', runId: 4 },
    { stream: 'stderr', text: 'UART stderr sample', kind: 'debug', runId: 4 },
  ];
  const proportions: DebugLayoutProportions = { sourceRatio: 0.6, topRatio: 0.65 };
  const noOp = () => {};
  let focusNonce = 0;
  let pendingScrollEvent = 0;
  function MessageFixture({ scrollEvent }: { scrollEvent: number }) {
    React.useLayoutEffect(() => {
      if (scrollEvent) {
        // A scroll event from the previous programmatic tail-follow can be
        // delivered after a burst enlarges the log but before paint.
        mount.querySelector<HTMLElement>('[data-testid="console-log"]')?.dispatchEvent(new Event('scroll'));
      }
    }, [scrollEvent]);
    return <MessageWindow messages={[]} consoleLogs={consoleLines} consoleLogsKey="fixture" consoleFocusNonce={focusNonce} />;
  }
  const renderFixtures = () => root.render(
    <I18nProvider>
      <div data-testid="messages-fixture" style={{ width: '1450px', height: '300px' }}>
        <MessageFixture scrollEvent={pendingScrollEvent} />
      </div>
      <div data-testid="debug-fixture" style={{ width: '850px', height: '600px' }}>
        <DebugWindow
          state={debugSession.getState()}
          sourceView={null}
          breakpoints={[]}
          designOptions={[]}
          elfOptions={[]}
          designKey=""
          elfKey=""
          onPickDesign={noOp}
          onPickElf={noOp}
          onUploadDesign={noOp}
          onUploadElf={noOp}
          onSetBreakpointEnabled={() => true}
          onRemoveBreakpoint={noOp}
          watchpoint={null}
          onWatchpointChange={(watchpoint: DebugWatchpoint | null) => void watchpoint}
          fstSnapshotOnHalt={true}
          onFstSnapshotChange={noOp}
          onSelectFrame={(frame: DebugFrame) => void frame}
          selectedFrameIndex={null}
          onReadMemory={noOp}
          onWriteMemory={noOp}
          onWriteRegister={noOp}
          onReadDisassembly={noOp}
          onRun={noOp}
          onHalt={noOp}
          onResume={noOp}
          onStep={noOp}
          onStepOver={noOp}
          onStop={noOp}
          onRestart={noOp}
          bottomTab="registers"
          onBottomTabChange={noOp}
          proportions={proportions}
          onProportionsChange={(next: DebugLayoutProportions, commit: boolean) => void [next, commit]}
        />
      </div>
    </I18nProvider>,
  );

  try {
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));

    const messageFixture = mount.querySelector('[data-testid="messages-fixture"]')!;
    const consoleTabs = messageFixture.querySelectorAll('.message-tab-btn[data-tab="console"]');
    assert(consoleTabs.length === 1, `expected one message Console tab, found ${consoleTabs.length}`);
    assert(!messageFixture.querySelector('.message-tab-btn[data-tab="compile"]'), 'obsolete Compile tab remains');
    assert(!messageFixture.querySelector('.message-tab-btn[data-tab="simulate"]'), 'obsolete Simulate tab remains');
    consoleTabs[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await new Promise(resolve => setTimeout(resolve, 0));
    const flowPane = messageFixture.querySelector('[data-testid="console-log"]');
    assert(flowPane, 'message Console pane did not open');
    for (const text of ['compile flow output', 'simulate flow output', 'toolbar flow failed', 'UART: hello from Debug', 'UART stderr sample']) {
      assert(flowPane.textContent?.includes(text), `Console omitted ${text}`);
    }

    const getConsolePane = () => messageFixture.querySelector<HTMLElement>('[data-testid="console-log"]')!;
    const atBottom = (pane: HTMLElement) => pane.scrollHeight - pane.scrollTop - pane.clientHeight <= 1;
    const scrollToTop = (pane: HTMLElement) => {
      pane.scrollTop = 0;
      pane.dispatchEvent(new Event('scroll'));
    };
    let pane = getConsolePane();
    assert(pane.scrollHeight > pane.clientHeight, 'Console scroll fixture did not overflow');
    assert(atBottom(pane), 'Console did not open at the latest output');

    scrollToTop(pane);
    consoleLines.push({ stream: 'stdout', text: 'Yosys synthesis streamed line 1', kind: 'toolbar', runId: 6 });
    focusNonce++;
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    pane = getConsolePane();
    assert(atBottom(pane), 'Starting synthesis did not restore tail-follow after scrolling up');

    scrollToTop(pane);
    const cappedLineCount = consoleLines.length;
    consoleLines.push({ stream: 'stdout', text: 'Yosys synthesis streamed line 2', kind: 'toolbar', runId: 6 });
    consoleLines.shift();
    assert(consoleLines.length === cappedLineCount, 'fixed-cap stream fixture changed its line count');
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    pane = getConsolePane();
    assert(!atBottom(pane), 'Streaming output pulled the reader away from older Console lines');

    pane.scrollTop = pane.scrollHeight;
    pane.dispatchEvent(new Event('scroll'));
    consoleLines.push({ stream: 'stdout', text: 'Yosys synthesis streamed line 3', kind: 'toolbar', runId: 6 });
    consoleLines.shift();
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    pane = getConsolePane();
    assert(atBottom(pane), 'Console stopped following synthesis output when the bounded log count stayed constant');
    assert(pane.lastElementChild?.textContent?.includes('Yosys synthesis streamed line 3'), 'latest synthesis line was not rendered');

    scrollToTop(pane);
    consoleLines.push({ stream: 'stdout', text: 'Yosys next synthesis run', kind: 'toolbar', runId: 7 });
    consoleLines.shift();
    focusNonce++;
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    pane = getConsolePane();
    assert(atBottom(pane), 'A new synthesis run did not resume Console tail-follow');

    for (let i = 0; i < 50; i++) {
      consoleLines.push({ stream: 'stdout', text: `Burst synthesis output ${i}`, kind: 'toolbar', runId: 7 });
    }
    pendingScrollEvent++;
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    pane = getConsolePane();
    assert(atBottom(pane), 'A delayed scroll event during a synthesis burst disabled Console tail-follow');
    consoleLines.push({ stream: 'stdout', text: 'Synthesis after burst', kind: 'toolbar', runId: 7 });
    renderFixtures();
    await new Promise(resolve => setTimeout(resolve, 50));
    assert(atBottom(getConsolePane()), 'Console did not continue following output after a delayed scroll event');

    const debugFixture = mount.querySelector('[data-testid="debug-fixture"]')!;
    assert(debugFixture.querySelector('[data-testid="debug-bottom-pane-registers"]'), 'Debug run-control pane did not render');
    assert(!debugFixture.querySelector('[data-testid="debug-bottom-tab-console"]'), 'Debug Console tab remains');
    assert(!debugFixture.querySelector('[data-testid="debug-bottom-pane-console"]'), 'Debug Console pane remains');

    output.textContent = 'PASS one shared Console renders Compile, Simulate, toolbar and Debug UART output\nPASS synthesis start restores tail-follow while streamed capped logs stay current\nPASS delayed scroll events during synthesis bursts do not interrupt tail-follow\nPASS manual scrollback remains stable during a running synthesis stream\nPASS Debug remains run-control UI without a Console tab or pane\n';
    document.body.dataset.status = 'passed';
  } catch (error) {
    output.textContent = `FAIL ${(error as Error).stack ?? error}`;
    document.body.dataset.status = 'failed';
  } finally {
    root.unmount();
    mount.remove();
    if (savedOrder === null) localStorage.removeItem('what-msg-tab-order');
    else localStorage.setItem('what-msg-tab-order', savedOrder);
  }
}

void run();
