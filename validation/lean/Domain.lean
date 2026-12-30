import Lean.Elab.Command
import Lean.Util.CollectAxioms
import Domain.Regression
import Domain.Parallel
import Domain.Quiescence
import Domain.Finalization
import Domain.Scoped
import Domain.ScopedExample
import Domain.Teardown
import Domain.Compact
import Domain.Publication

-- 在 validation/lean 中执行 lake build，工具链由 lean-toolchain 固定，无第三方依赖。
-- 依据 ZIL-0.10 spec/scope.md §§3–5、7–10。模型使用已解析的域身份和显式借用终点。
-- Model 给出静态规则 Check 与独立的按地址执行语义 run。via 为所有者名，none 表示经已有借用访问。
-- 一个域共用一种指针字段布局，字段按不相交叶子建模。按域和字段保守排斥冲突，不依赖对象互异。
-- 跨域边指向较早建立的域，活的类型依赖阻止目标域先结束。并入时存活的本段指针组成结果。
-- Erasure 将域操作降为无权限标记的槽指令，Monitor 在真实槽地址上检查别名和回收。
-- Safety 证明通过静态核验的控制流在任意有限执行前缀上满足访问安全，到达终点时所有域均已回收。
-- Borrow 证明共享借用期间的字段稳定和独占访问，Teardown 证明分步释放对保留根不可见。
-- Extension.relativeSafety 是相对安全定理。普通系统须满足 BaseSound，两个分配空间隔离。
-- 保存到容器或闭包的域根单独保活。域对普通存储的共享借用随并入移交，不允许静默失效。
-- Client 给出具体所有权模型和双向越界的反事实验证。基语言独自安全不足以推出组合安全。
-- Decision.Backend.compilerSafety 由直线域程序的自动核验成功推出目标安全。两条可空后继均须通过。
-- 对照 crates/zil-semantics/src/transfer.rs、borrow.rs。尚未证明 Rust 检查器与本演算的对应。
-- Parallel 证明固定借用集合下的读写交错无冲突，子任务结束后父程序可恢复。
-- 内建不等判断允许按两个稳定根拆分写权。跟随边后必须重新判断目标是否分离。
-- Quiescence 证明任务挂起时的在途访问安全，取消与句柄丢弃均不能代替访问静止。
-- Finalization 核验关闭前的所有者析构、关闭后的普通资源清理与存储释放。
-- Scoped 在显式控制流图上统一检查所有出口。任务只执行已声明的字段操作，每个登记至多一笔在途访问。
-- safeCore 无外部调用。scopeSafety 要求每个 trust 实现在所有合规输入上满足合同且无内部未定义行为。
-- 具体执行器、裸指针和 FFI 不在模型内。
-- Compact 单独核验紧凑偏移计算，保留基址、分配器实现和 LLVM 降低仍需独立验证。
-- Publication 形式化可操作复合行缓冲（支持同源外部共享借用重复入表与动态索引）、
-- 仅沿独占边闭包的结构写可达性可靠性、纯域句柄复制解耦，以及从空状态出发的循环 CFG 见证。
open ZIL.Domain

-- Check all imported domain theorems, including private examples, on every clean build.
open Lean in
run_cmd do
  let hdr := (← getEnv).header
  let mut checked : Nat := 0
  for name in hdr.moduleNames, mod in hdr.moduleData do
    if (`Domain).isPrefixOf name then
      for decl in mod.constants do
        if decl.isTheorem then
          for dep in ← collectAxioms decl.name do
            unless #[`propext, `Quot.sound, `Classical.choice].contains dep do
              throwError "Unexpected dependency {dep} in {decl.name}"
          checked := checked + 1
  if checked == 0 then throwError "No domain theorems checked"
  logInfo m!"Axiom audit passed for {checked} theorem declarations"

#print axioms Scoped.scopeSafety
#print axioms Scoped.safeCore
#print axioms Scoped.contractRequired
#print axioms Scoped.Example.allSchedules
#print axioms Scoped.Example.earlyReleaseRejected
#print axioms Scoped.Example.cancellation
#print axioms Cleanup.exitSafety
#print axioms Cleanup.duringDrop
#print axioms Async.suspensionSafety
#print axioms Async.pendingNoRace
#print axioms Async.terminal
#print axioms Async.noReturn
#print axioms Parallel.parallelSafety
#print axioms Parallel.Example.disjointWrites
#print axioms Parallel.Example.guardedWrites
#print axioms Decision.Backend.compilerSafety
#print axioms Decision.ringCompiledSafe
#print axioms Decision.rejected
#print axioms Extension.relativeSafety
#print axioms Extension.Client.mixedSafe
#print axioms Extension.Client.hiddenRootRequired
#print axioms Extension.Client.externalLoanRequired
#print axioms memorySafety
#print axioms lowerCorrect
#print axioms rawReady
#print axioms frozen
#print axioms teardownSafety
#print axioms Compact.compactSafety
#print axioms Examples.ringSafe
#print axioms Examples.nestedSafe
#print axioms Publication.rowBuf_push_duplicate_shared_origin
#print axioms Publication.rowBuf_dynamic_get_safe
#print axioms Publication.rowBuf_commit_preserves
#print axioms Publication.rowBuf_host_step_preserves
#print axioms Publication.rowBuf_rollback_discharges
#print axioms Publication.rowBuf_compact_fits
#print axioms Publication.mutReach_sound_disjoint
#print axioms Publication.mutReach_catches_container_borrow
#print axioms Publication.mutReach_catches_duplicate_exclusive
#print axioms Publication.carried_shared_blocks_source_mutation
#print axioms Publication.mutReach_admits_duplicate_shared_unlike_reachAll
#print axioms Publication.pure_scope_ptr_restore_compatible
#print axioms Publication.cyclicCfgRowsSafe
#print axioms Publication.cyclicCfgRowsWitness
