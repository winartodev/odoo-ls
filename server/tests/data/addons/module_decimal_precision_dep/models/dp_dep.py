from odoo import fields, models


class DpDep(models.Model):
    _name = 'dp.dep'
    _description = 'Decimal precision dependent'

    price = fields.Float(digits='DP Alpha')
    price_dep = fields.Float(digits='DP Dep')
    price_partial = fields.Float(digits='DP ')
