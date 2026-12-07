"""Deterministic maintenance scope, using the existing business execution path.

Register a new task for this contract. It cannot close an original full business
task. The two semantic checks remain not_run and no judge transport is started.
"""
from . import observer, judge
from .service import prepare, bind_task
from .observer import inventory, source_digest, source_sha256

OVERALL_CONTRACT = judge.MAINTENANCE
SCOPE = 'construction maintenance action contract; original semantic checks not_run'


class Feedback(observer.Feedback):
    def __init__(self, task, out, bench, contract=OVERALL_CONTRACT):
        judge.require(contract == OVERALL_CONTRACT, 'maintenance contract differs')
        super().__init__(task, out, bench, contract)
        self.artifact.update(path=__file__, sha256=observer.inventory(__file__),
                             dependencies={name: observer.inventory(observer.Path(__file__).with_name(name))
                                           for name in ('observer.py', 'service.py', 'guard.py')})


def validate_check(directory, item, work_id, contract=OVERALL_CONTRACT, verify_id=None, verify_command=None):
    judge.require(contract == OVERALL_CONTRACT, 'maintenance contract differs')
    return observer.validate_check(directory, item, work_id, contract, verify_id, verify_command)


def seal_business_evidence(directory, work_id):
    return observer.seal_business_evidence(directory, work_id, OVERALL_CONTRACT)


def consume_business_evidence(directory, run, task):
    return observer.consume_business_evidence(directory, run, task, OVERALL_CONTRACT)
