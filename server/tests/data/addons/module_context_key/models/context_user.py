from odoo import api, fields, models


class ContextKeyUser(models.Model):
    _name = 'context.key.user'
    _description = 'Context key users'

    partner_id = fields.Many2one('res.partner', context={'ck_field_key': True})
    flag = fields.Boolean(compute='_compute_flag')

    @api.depends_context('ck_depends_key')
    def _compute_flag(self):
        for rec in self:
            rec.flag = bool(self.env.context.get('ck_with_key'))

    def use_context(self):
        ctx = {'ck_dict_key': 1}
        ctx['ck_subscript_set'] = 2
        value = ctx['ck_dict_key']
        other = self.with_context(ck_with_key=1, ck_other=2)
        self.with_context({'ck_with_dict': 1})
        action = {'name': 'x', 'context': {'ck_action_key': 1}}
        read = self.env.context.get('ck_with_key')
        partial = self.env.context.get('ck_')
        filled = self.env.context.get('ck_with_key', False)
        self.with_context(ck_depends_key=1)
        xml_read = self.env.context.get('ck_xml_field')
        xml_attr_read = self.env.context.get('ck_xml_attr')
        d = {'ck_not_context': 1}
        plain = d.get('ck_')
        return value, other, action, read, partial, filled, plain, xml_read, xml_attr_read
