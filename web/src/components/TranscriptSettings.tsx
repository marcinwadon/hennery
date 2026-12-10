import { setToolDisplay, useToolDisplay } from '../lib/toolDisplay'
import { RadioGroup } from './ui/RadioGroup'

export default function TranscriptSettings() {
  const value = useToolDisplay()
  return <section className="card" aria-labelledby="transcript-settings-heading">
    <h2 id="transcript-settings-heading">Conversation</h2>
    <RadioGroup label="Tools and terminal output" value={value} onChange={setToolDisplay} options={[
      { value: 'collapsed', label: 'Collapsed' },
      { value: 'expanded', label: 'Expanded' },
    ]} />
    <p className="hint">Default display for tool groups, tool details and terminal output in this browser. You can still expand or collapse each item.</p>
  </section>
}
