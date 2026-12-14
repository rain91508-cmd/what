import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { OpenProjectDialog } from '../components/ProjectDialogs';
import { ProjectFilesPanel } from '../components/ProjectFilesPanel';
import { I18nProvider } from '../i18n/context';
import * as store from '../modules/sim/projectStore';

const output = document.querySelector<HTMLElement>('#results')!;
const mount = document.querySelector<HTMLElement>('#test-mount')!;

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function waitFor<T>(
  read: () => T | null | undefined | false,
  description: string,
  timeoutMs = 5000,
): Promise<T> {
  const startedAt = Date.now();
  while (Date.now() - startedAt < timeoutMs) {
    const value = read();
    if (value) return value as T;
    await new Promise(resolve => setTimeout(resolve, 20));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function run(): Promise<void> {
  const projectName = `Delete Refresh Regression ${Date.now()}`;
  const dialogHost = document.createElement('div');
  const panelHost = document.createElement('div');
  mount.append(dialogHost, panelHost);
  let dialogRoot: Root | null = null;
  let panelRoot: Root | null = null;
  let signalDeleteStarted!: () => void;
  let releaseDelete!: () => void;
  const deleteStarted = new Promise<void>(resolve => { signalDeleteStarted = resolve; });
  const deletionGate = new Promise<void>(resolve => { releaseDelete = resolve; });
  const deletion = { operation: null as Promise<void> | null };
  let openedEntry = '';

  try {
    await store.createProject(projectName, 'browser integration test');

    dialogRoot = createRoot(dialogHost);
    dialogRoot.render(
      <I18nProvider>
        <OpenProjectDialog
          onOpen={() => undefined}
          onDelete={(name) => {
            signalDeleteStarted();
            deletion.operation = (async () => {
              await deletionGate;
              await store.deleteProject(name);
            })();
            return deletion.operation;
          }}
          onCancel={() => undefined}
        />
      </I18nProvider>,
    );

    panelRoot = createRoot(panelHost);
    panelRoot.render(
      <I18nProvider>
        <ProjectFilesPanel
          name="single-click-tree-regression"
          readOnly={false}
          files={[]}
          tree={[
            { path: 'src', kind: 'dir', size: 0, mtime: 0 },
            { path: 'src/main.v', kind: 'file', size: 12, mtime: 0 },
          ]}
          includePaths={[]}
          explorerFiles={[]}
          stale={false}
          building={false}
          simulating={false}
          buildNonce={0}
          onOpenEntry={(path) => { openedEntry = path; }}
          onRefresh={() => undefined}
          onCreateEntry={() => undefined}
          onRenameEntry={() => undefined}
          onDeleteEntry={() => undefined}
          onAddToProject={() => undefined}
          onRemoveFromProject={() => undefined}
          onAddFiles={() => undefined}
          onMoveFile={() => undefined}
          snapshotFiles={[]}
          onOpenSnapshotFile={() => undefined}
        />
      </I18nProvider>,
    );

    const projectRow = () => dialogHost.querySelector<HTMLElement>(
      `[data-project="${projectName}"]`,
    );
    const row = await waitFor(projectRow, 'the test project in Open Project');
    const deleteButton = row.querySelector<HTMLButtonElement>('button[title]');
    assert(deleteButton, 'Open Project row has no delete button');
    deleteButton.click();

    const confirmDelete = await waitFor(() => {
      const currentRow = projectRow();
      return Array.from(currentRow?.querySelectorAll<HTMLButtonElement>('button') ?? [])
        .find(button => button.textContent?.includes('?')) ?? null;
    }, 'the delete confirmation button');
    confirmDelete.click();
    await deleteStarted;
    assert(
      Array.from(projectRow()?.querySelectorAll<HTMLButtonElement>('button') ?? [])
        .some(button => button.textContent?.includes('?')),
      'the dialog refreshed its delete confirmation before deletion completed',
    );
    releaseDelete();
    await waitFor(() => !projectRow(), 'the deleted project to disappear from Open Project');

    const treeRow = (path: string) => panelHost.querySelector<HTMLElement>(
      `.project-file-list [data-path="${path}"]`,
    );
    const sourceFolder = await waitFor(() => treeRow('src'), 'the source folder row');
    await waitFor(() => treeRow('src/main.v'), 'the initially expanded source file');
    sourceFolder.click();
    await waitFor(() => !treeRow('src/main.v'), 'a single click to collapse the source folder');
    sourceFolder.click();
    await waitFor(() => treeRow('src/main.v'), 'a single click to expand the source folder');
    assert(!openedEntry, 'clicking a directory should not open a file');

    output.textContent =
      'PASS Open Project refresh waits until deletion completes\n' +
      'PASS a single left click collapses and expands file-tree folders\n';
    document.body.dataset.status = 'passed';
  } catch (error) {
    output.textContent = `FAIL ${(error as Error).stack ?? error}`;
    document.body.dataset.status = 'failed';
  } finally {
    releaseDelete();
    await deletion.operation?.catch(() => undefined);
    dialogRoot?.unmount();
    panelRoot?.unmount();
    await store.deleteProject(projectName).catch(() => undefined);
    dialogHost.remove();
    panelHost.remove();
  }
}

void run();
