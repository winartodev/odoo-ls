from odoo import api, fields, models


class OverrideBase(models.Model):
    _name = 'override.base'
    _description = 'Models whose methods are overridden'

    name = fields.Char()
    total = fields.Integer(compute='_compute_total')

    @api.model_create_multi
    def create(self, vals_list):
        return super().create(vals_list)

    @api.depends('name')
    def _compute_total(self):
        for record in self:
            record.total = 1

    def action_confirm(self):
        return True

    def action_cancel(self):
        self.write({'name': False})

    def forward_all(self, first, /, second, *args, flag=False, **kwargs):
        return first

    @api.model
    def helper_model(self, key, default=None):
        return default

    @api.onchange('name')
    def _onchange_name(self):
        self.total = 0

    def shared_name(self, base_arg):
        return base_arg
