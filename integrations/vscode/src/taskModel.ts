import type { CuenvTask, TaskDependency } from './types';

/** The fields tasks and groups share in `cuenv task --output json`. */
interface NodeFields {
    description?: string | null;
    dependsOn?: TaskDependency[];
}

/** A task or group node; a sequence is an array and has neither field. */
function fields(task: CuenvTask): NodeFields {
    const node = task.node;
    return typeof node === 'object' && node !== null && !Array.isArray(node) ? (node as NodeFields) : {};
}

export function taskDescription(task: CuenvTask): string | undefined {
    return fields(task).description || undefined;
}

/** The names a task depends on. Dependencies that name no task are left out. */
export function taskDependencies(task: CuenvTask): string[] {
    const names: string[] = [];
    for (const dependency of fields(task).dependsOn ?? []) {
        const name = typeof dependency === 'string' ? dependency : dependency?._name;
        if (typeof name === 'string' && name.length > 0) {
            names.push(name);
        }
    }
    return names;
}
