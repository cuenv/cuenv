import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { taskDependencies, taskDescription } from './taskModel';
import type { CuenvTask } from './types';

// Entries as `cuenv task --output json` prints them (0.94.0): the task is under
// `node`, and a dependency is an object that names its target.
const build: CuenvTask = {
    name: 'docs.deploy',
    original_name: 'docs.deploy',
    is_group: false,
    source_file: 'env.cue',
    needs_arguments: false,
    node: {
        command: 'wrangler',
        args: ['deploy'],
        description: 'Deploy the docs',
        dependsOn: [{ _name: 'docs.build' }, 'lint', { other: 1 }, { _name: '' }]
    }
};

const group: CuenvTask = {
    name: 'checks',
    is_group: true,
    node: { type: 'group', description: 'All checks', dependsOn: [{ _name: 'setup' }], lint: { command: 'echo' } }
};

const sequence: CuenvTask = {
    name: 'steps',
    is_group: true,
    node: [{ command: 'echo' }, { command: 'echo' }]
};

test('taskDescription reads the description of a task and of a group', () => {
    assert.equal(taskDescription(build), 'Deploy the docs');
    assert.equal(taskDescription(group), 'All checks');
});

test('taskDescription is undefined for a null description and for a sequence', () => {
    assert.equal(taskDescription({ ...build, node: { command: 'echo', description: null } }), undefined);
    assert.equal(taskDescription(sequence), undefined);
});

test('taskDependencies names targets and skips what names none', () => {
    assert.deepEqual(taskDependencies(build), ['docs.build', 'lint']);
    assert.deepEqual(taskDependencies(group), ['setup']);
});

test('taskDependencies is empty without dependencies and for a sequence', () => {
    assert.deepEqual(taskDependencies({ ...build, node: { command: 'echo' } }), []);
    assert.deepEqual(taskDependencies(sequence), []);
});
